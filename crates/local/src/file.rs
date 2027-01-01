//! Reading and writing `.sql` files without changing more than was edited.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How a file stores its text. Saving keeps it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Encoding {
    /// New files get a byte order mark: without one, sqlcmd and SSMS read the
    /// file in the computer's code page.
    #[default]
    Utf8Mark,
    Utf8,
    Utf16,
    Utf16Big,
    /// The computer's own code page, as older tools save it.
    CodePage,
}

impl Encoding {
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8Mark => "UTF-8 with BOM",
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16 => "UTF-16",
            Encoding::Utf16Big => "UTF-16 big endian",
            Encoding::CodePage => "Windows code page",
        }
    }
}

/// What a file looked like when we last read or wrote it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

/// A file on disk and how to write it back.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Script {
    pub path: PathBuf,
    pub encoding: Encoding,
    /// Every line ends with CR LF. Mixed files are kept as they are.
    crlf: bool,
    stamp: Option<Stamp>,
}

/// Writes a text as UTF-16 with its mark, as SSMS writes plans.
pub fn write_utf16(path: &Path, text: &str) -> io::Result<()> {
    let units = std::iter::once(0xFEFF).chain(text.encode_utf16());
    std::fs::write(path, units.flat_map(u16::to_le_bytes).collect::<Vec<u8>>())
}

const TOO_LARGE: u64 = 512 << 20;

impl Script {
    pub fn open(path: &Path) -> io::Result<(Self, String)> {
        let path = std::path::absolute(path)?;
        let stamp = stamp(&path)?;
        if stamp.len > TOO_LARGE {
            return Err(io::Error::other("The file is larger than 512 MB."));
        }
        let (text, encoding) = decode(&std::fs::read(&path)?)?;
        let crlf = all_crlf(&text);
        Ok((Self { path, encoding, crlf, stamp: Some(stamp) }, text))
    }

    /// A file that does not exist yet.
    pub fn new(path: PathBuf) -> Self {
        Self { path, encoding: Encoding::default(), crlf: true, stamp: None }
    }

    /// Keeps the encoding under another name.
    pub fn renamed(&self, path: PathBuf) -> Self {
        Self { path, stamp: None, ..self.clone() }
    }

    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    /// Someone else changed or deleted the file since we last saw it. For a file
    /// we have not written yet, that means it already exists.
    pub fn changed_outside(&self) -> bool {
        stamp(&self.path).ok() != self.stamp
    }

    /// Saves the text. Characters the old encoding cannot hold switch the file
    /// to UTF-8, and the new encoding is returned as a notice.
    pub fn save(&mut self, text: &str) -> io::Result<Option<Encoding>> {
        let text = if self.crlf { to_crlf(text) } else { text.into() };
        let (bytes, encoding) = match encode(&text, self.encoding) {
            Some(b) => (b, self.encoding),
            None => (encode(&text, Encoding::Utf8Mark).unwrap_or_default(), Encoding::Utf8Mark),
        };
        profiles::write_safely(&self.path, &bytes)?;
        let changed = encoding != self.encoding;
        self.encoding = encoding;
        self.stamp = stamp(&self.path).ok();
        Ok(changed.then_some(encoding))
    }
}

fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = std::fs::metadata(path)?;
    if m.is_dir() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    Ok(Stamp { modified: m.modified().ok(), len: m.len() })
}

/// No line ends with a bare LF. A file without lines counts as well.
fn all_crlf(text: &str) -> bool {
    let b = text.as_bytes();
    b.iter().enumerate().all(|(i, c)| *c != b'\n' || (i > 0 && b[i - 1] == b'\r'))
}

fn to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    let mut last = '\0';
    for c in text.chars() {
        if c == '\n' && last != '\r' {
            out.push('\r');
        }
        out.push(c);
        last = c;
    }
    out
}

fn decode(b: &[u8]) -> io::Result<(String, Encoding)> {
    let wide = |b: &[u8], read: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| read(*c)).collect();
        String::from_utf16(&units).map_err(|_| io::Error::other("The file is not valid UTF-16 text."))
    };
    match b {
        [0xEF, 0xBB, 0xBF, rest @ ..] => {
            let text = std::str::from_utf8(rest).map_err(|_| io::Error::other("The file is not valid UTF-8 text."))?;
            Ok((text.into(), Encoding::Utf8Mark))
        }
        [0xFF, 0xFE, rest @ ..] => Ok((wide(rest, u16::from_le_bytes)?, Encoding::Utf16)),
        [0xFE, 0xFF, rest @ ..] => Ok((wide(rest, u16::from_be_bytes)?, Encoding::Utf16Big)),
        _ if b.contains(&0) => Err(io::Error::other("This does not look like a text file.")),
        _ => match std::str::from_utf8(b) {
            Ok(s) => Ok((s.into(), Encoding::Utf8)),
            Err(_) => Ok((code_page_to_text(b)?, Encoding::CodePage)),
        },
    }
}

/// `None` if the encoding cannot hold the text.
fn encode(text: &str, e: Encoding) -> Option<Vec<u8>> {
    let wide = |mark: [u8; 2], write: fn(u16) -> [u8; 2]| mark.into_iter().chain(text.encode_utf16().flat_map(write)).collect();
    match e {
        Encoding::Utf8 => Some(text.into()),
        Encoding::Utf8Mark => Some([b"\xEF\xBB\xBF", text.as_bytes()].concat()),
        Encoding::Utf16 => Some(wide([0xFF, 0xFE], u16::to_le_bytes)),
        Encoding::Utf16Big => Some(wide([0xFE, 0xFF], u16::to_be_bytes)),
        // The round trip catches every character that Windows would replace.
        Encoding::CodePage => text_to_code_page(text).filter(|b| code_page_to_text(b).is_ok_and(|t| t == text)),
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(page: u32, flags: u32, from: *const u8, len: i32, to: *mut u16, room: i32) -> i32;
    fn WideCharToMultiByte(
        page: u32,
        flags: u32,
        from: *const u16,
        len: i32,
        to: *mut u8,
        room: i32,
        fallback: *const u8,
        used: *mut i32,
    ) -> i32;
}

/// The computer's code page.
const ANSI: u32 = 0;

fn code_page_to_text(b: &[u8]) -> io::Result<String> {
    if b.is_empty() {
        return Ok(String::new());
    }
    let len = i32::try_from(b.len()).map_err(io::Error::other)?;
    let mut wide = vec![0u16; b.len()];
    // SAFETY: a code page never gives more units than bytes, and both lengths
    // are those of the buffers.
    let n = unsafe { MultiByteToWideChar(ANSI, 0, b.as_ptr(), len, wide.as_mut_ptr(), len) };
    if n <= 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&wide[..n as usize]))
}

fn text_to_code_page(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() {
        return Some(vec![]);
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let (len, room) = (i32::try_from(wide.len()).ok()?, i32::try_from(wide.len() * 4).ok()?);
    let mut out = vec![0u8; room as usize];
    // SAFETY: both lengths are those of the buffers; the last two may be null.
    let n = unsafe { WideCharToMultiByte(ANSI, 0, wide.as_ptr(), len, out.as_mut_ptr(), room, std::ptr::null(), std::ptr::null_mut()) };
    (n > 0).then(|| {
        out.truncate(n as usize);
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Temp;

    #[test]
    fn every_encoding_comes_back_unchanged() {
        let t = Temp::new("encodings");
        let text = "SELECT N'سلام 😀'\r\nGO\r\n";
        for e in [Encoding::Utf8, Encoding::Utf8Mark, Encoding::Utf16, Encoding::Utf16Big] {
            let path = t.0.join("a.sql");
            let before = encode(text, e).unwrap();
            std::fs::write(&path, &before).unwrap();
            let (mut s, read) = Script::open(&path).unwrap();
            assert_eq!((read.as_str(), s.encoding), (text, e));
            assert_eq!(s.save(&read).unwrap(), None);
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn code_page_files_switch_only_when_they_must() {
        let t = Temp::new("codepage");
        let path = t.0.join("a.sql");
        std::fs::write(&path, b"-- caf\xE9\n").unwrap();
        let (mut s, text) = Script::open(&path).unwrap();
        assert_eq!(s.encoding, Encoding::CodePage);
        assert_eq!(s.save(&text).unwrap(), None);
        assert_eq!(std::fs::read(&path).unwrap(), b"-- caf\xE9\n");
        // No code page has all of these.
        assert_eq!(s.save("سلام 日本 é").unwrap(), Some(Encoding::Utf8Mark));
        assert_eq!(Script::open(&path).unwrap().1, "سلام 日本 é");
    }

    #[test]
    fn line_endings_follow_the_file() {
        let t = Temp::new("lines");
        for (before, typed, after) in
            [("a\r\nb", "a\r\nx\nb", "a\r\nx\r\nb"), ("a\nb", "a\nx\nb", "a\nx\nb"), ("a\r\nb\nc", "a\r\nb\nc\n", "a\r\nb\nc\n")]
        {
            let path = t.0.join("a.sql");
            std::fs::write(&path, before).unwrap();
            let (mut s, _) = Script::open(&path).unwrap();
            s.save(typed).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), after);
        }
    }

    #[test]
    fn notices_changes_made_elsewhere() {
        let t = Temp::new("outside");
        let path = t.0.join("a.sql");
        let mut s = Script::new(path.clone());
        assert!(!s.changed_outside());
        s.save("one").unwrap();
        assert!(!s.changed_outside());
        // Longer than the first one with its mark, as both may be written in the same tick of the clock.
        std::fs::write(&path, "much longer").unwrap();
        assert!(s.changed_outside());
        assert!(Script::new(path.clone()).changed_outside(), "would replace an existing file");
        std::fs::remove_file(&path).unwrap();
        assert!(s.changed_outside());
    }

    #[test]
    fn refuses_what_is_not_text() {
        let t = Temp::new("binary");
        let path = t.0.join("a.bak");
        std::fs::write(&path, b"MZ\0\0").unwrap();
        assert!(Script::open(&path).is_err());
        assert!(Script::open(&t.0).is_err(), "a folder");
        assert_eq!(std::fs::read_dir(&t.0).unwrap().count(), 1, "nothing is left behind");
    }
}
