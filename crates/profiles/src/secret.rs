//! Passwords in Windows Credential Manager.

use crate::APP_ID;
use std::io;
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{PCWSTR, PWSTR};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn target(id: &str) -> Vec<u16> {
    wide(&format!("{APP_ID}/{id}"))
}

pub fn write(id: &str, user: &str, password: &str) -> io::Result<()> {
    let (mut target, mut user) = (target(id), wide(user));
    let mut blob: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let c = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        UserName: PWSTR(user.as_mut_ptr()),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        // Stays on this computer; does not roam.
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: every pointer refers to a local buffer that outlives the call.
    let r = unsafe { CredWriteW(&c, 0) };
    blob.fill(0);
    r.map_err(io::Error::other)
}

pub fn read(id: &str) -> Option<String> {
    let target = target(id);
    let mut found = std::ptr::null_mut();
    // SAFETY: on success Windows returns a credential that we free below.
    unsafe {
        CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut found).ok()?;
        let c = &*found;
        let units = if c.CredentialBlobSize == 0 {
            vec![]
        } else {
            let b = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
            b.as_chunks::<2>().0.iter().map(|x| u16::from_le_bytes(*x)).collect::<Vec<_>>()
        };
        CredFree(found.cast());
        String::from_utf16(&units).ok()
    }
}

/// Deleting a password that was never saved is fine.
pub fn delete(id: &str) -> io::Result<()> {
    let target = target(id);
    // SAFETY: the target is a valid, terminated string.
    match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
        Err(e) if e.code() != ERROR_NOT_FOUND.to_hresult() => Err(io::Error::other(e)),
        _ => Ok(()),
    }
}
