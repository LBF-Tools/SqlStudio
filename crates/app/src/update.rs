//! New versions. The app only looks for one when it is asked to.
//!
//! Files are fetched with the HTTP client of Windows. It uses the certificates
//! and the proxy that are set up on the computer, and saves 4 MB of program that
//! the updater's own client would need.

use crate::ask::notice;
use gpui_kit::*;
use std::ffi::c_void;
use std::io::Write;
use std::path::Path;
use std::sync::mpsc::Sender;
use velopack::{Error, UpdateCheck, UpdateManager, VelopackApp, VelopackAsset, VelopackAssetFeed, bundle::Manifest, sources::UpdateSource};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR};

/// Where new versions are published: the files of the newest release on GitHub.
/// Another place can be given when the program is built.
const PLACE: &str = match option_env!("APP_UPDATES") {
    Some(place) => place,
    None => "https://github.com/LBF-Tools/SqlStudio/releases/latest/download",
};

/// Has to come first in the program: the installer starts it to finish its work.
/// Also puts an update in place that was downloaded the last time.
pub fn finish_install() {
    VelopackApp::build().run();
}

/// Looks for a newer version and downloads it.
pub fn check(window: &mut Window, cx: &mut App) {
    notice("Looking for a new version...".into(), false, window, cx);
    let work = cx.background_executor().spawn(async move { download(PLACE) });
    window
        .spawn(cx, async move |cx| {
            let result = work.await;
            let _ = cx.update(|window, cx| match result {
                Ok(text) => notice(text, false, window, cx),
                Err(e) => notice(format!("Looking for a new version failed: {e}"), true, window, cx),
            });
        })
        .detach();
}

fn download(place: &'static str) -> Result<String, String> {
    let manager = UpdateManager::new(Web(place), None, None).map_err(|e| match e {
        Error::NotInstalled(_) => "this copy was not installed with the installer".into(),
        e => e.to_string(),
    })?;
    match manager.check_for_updates().map_err(|e| e.to_string())? {
        UpdateCheck::UpdateAvailable(new) => {
            // Also compares the checksum of what came.
            manager.download_updates(&new, None).map_err(|e| e.to_string())?;
            Ok(format!("Version {} was downloaded. It is used from the next start on.", new.TargetFullRelease.Version))
        }
        _ => Ok("This is the newest version.".into()),
    }
}

/// A folder on the web with what `cargo xtask package` made.
#[derive(Clone)]
struct Web(&'static str);

impl UpdateSource for Web {
    fn get_release_feed(&self, channel: &str, _: &Manifest, _: &str) -> Result<VelopackAssetFeed, Error> {
        let mut list = vec![];
        fetch(self.0, &format!("releases.{channel}.json"), &mut list).map_err(|e| {
            let missing = e.to_string().contains("answered 404");
            if missing { Error::Other("no version has been published yet".into()) } else { e }
        })?;
        Ok(serde_json::from_slice(&list)?)
    }

    fn download_release_entry(&self, asset: &VelopackAsset, file: &Path, _: Option<Sender<i16>>) -> Result<(), Error> {
        fetch(self.0, &asset.FileName, &mut std::fs::File::create(file)?)
    }
}

/// Closes what WinHTTP opened.
struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void) -> Result<Self, Error> {
        if h.is_null() { Err(std::io::Error::last_os_error().into()) } else { Ok(Self(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: it is open, and nothing uses it any more.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Host, port and folder of an address. Only https is safe enough for programs.
fn parts(place: &str) -> Option<(&str, u16, &str)> {
    let (host, folder) = place.strip_prefix("https://")?.split_once('/').unwrap_or((place.strip_prefix("https://")?, ""));
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (host, 443),
    };
    (!host.is_empty()).then_some((host, port, folder.trim_end_matches('/')))
}

/// Writes a file from the web. Only from https addresses, also after a redirection.
pub fn fetch(place: &str, name: &str, to: &mut dyn Write) -> Result<(), Error> {
    let bad = |text: &str| Error::Other(text.into());
    let (host, port, folder) = parts(place).ok_or_else(|| bad("the address of the updates is not an https address"))?;
    if name.contains(['/', '\\', '?', '#']) || name.contains("..") {
        return Err(bad("the list of versions has a file name that is not allowed"));
    }
    let path = if folder.is_empty() { format!("/{name}") } else { format!("/{folder}/{name}") };
    let none = PCWSTR::null();
    // SAFETY: every handle lives until the end of this function, in the order
    // WinHTTP asks for, and every buffer is as long as it is said to be.
    unsafe {
        let session = Handle::new(WinHttpOpen(&HSTRING::from("updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000).map_err(std::io::Error::from)?;
        let connection = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
        let get = WinHttpOpenRequest(
            connection.0,
            &HSTRING::from("GET"),
            &HSTRING::from(path),
            none,
            none,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        let request = Handle::new(get)?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(std::io::Error::from)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(std::io::Error::from)?;
        let (mut status, mut size) = (0u32, 4u32);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(request.0, what, none, Some((&raw mut status).cast()), &mut size, std::ptr::null_mut())
            .map_err(std::io::Error::from)?;
        if status != 200 {
            return Err(bad(&format!("the server answered {status} for {name}")));
        }
        let mut buffer = vec![0u8; 64 << 10];
        loop {
            let mut n = 0;
            WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut n).map_err(std::io::Error::from)?;
            if n == 0 {
                return Ok(());
            }
            to.write_all(&buffer[..n as usize])?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn only_safe_addresses_are_used() {
        assert!(parts(PLACE).is_some(), "{PLACE}");
        assert_eq!(parts("https://a.example/x/y/"), Some(("a.example", 443, "x/y")));
        assert_eq!(parts("https://a.example:8443"), Some(("a.example", 8443, "")));
        assert_eq!(parts("http://a.example/x"), None);
        assert_eq!(parts("https:///x"), None);
        for name in ["../x", "a/b", "a\\b", "x?y"] {
            assert!(fetch("https://a.invalid", name, &mut vec![]).is_err());
        }
    }

    /// Needs the internet, so it only runs when asked for.
    #[test]
    #[ignore = "uses the internet"]
    fn files_are_fetched() {
        let mut got = vec![];
        fetch("https://raw.githubusercontent.com/rust-lang/rust/main", "COPYRIGHT", &mut got).unwrap();
        assert!(String::from_utf8(got).unwrap().contains("Rust"));
        let missing = fetch("https://raw.githubusercontent.com/rust-lang/rust/main", "nothing-here", &mut vec![]);
        assert!(missing.unwrap_err().to_string().contains("404"));
        // The files of a release on GitHub are somewhere else, and it says where.
        let mut got = vec![];
        fetch("https://github.com/cli/cli/releases/download/v2.60.0", "gh_2.60.0_checksums.txt", &mut got).unwrap();
        assert!(String::from_utf8(got).unwrap().contains("windows_amd64"));
    }
}
