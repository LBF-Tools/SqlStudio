//! The memory budget and temp file shared by the results of one tab.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Dropping the last user of a storage closes the file, and Windows deletes it,
/// even after a crash.
#[derive(Debug)]
pub struct Storage {
    limit: usize,
    used: AtomicUsize,
    dir: PathBuf,
    file: OnceLock<File>,
    end: AtomicU64,
}

impl Storage {
    /// Results stay in memory up to `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self { limit, used: AtomicUsize::new(0), dir: std::env::temp_dir(), file: OnceLock::new(), end: AtomicU64::new(0) }
    }

    pub fn memory_used(&self) -> usize {
        self.used.load(Relaxed)
    }

    pub fn disk_used(&self) -> u64 {
        self.end.load(Relaxed)
    }

    /// Takes `size` bytes of the budget if they are free.
    pub(crate) fn reserve(&self, size: usize) -> bool {
        self.used.try_update(Relaxed, Relaxed, |u| u.checked_add(size).filter(|n| *n <= self.limit)).is_ok()
    }

    pub(crate) fn release(&self, size: usize) {
        self.used.fetch_sub(size, Relaxed);
    }

    /// Appends bytes and returns where they start.
    pub(crate) fn write(&self, mut bytes: &[u8]) -> io::Result<u64> {
        let file = self.file()?;
        let start = self.end.fetch_add(bytes.len() as u64, Relaxed);
        let mut at = start;
        while !bytes.is_empty() {
            let n = file.seek_write(bytes, at)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
            at += n as u64;
        }
        Ok(start)
    }

    pub(crate) fn read(&self, mut at: u64, len: usize) -> io::Result<Vec<u8>> {
        let file = self.file()?;
        let mut out = vec![0; len];
        let mut rest = &mut out[..];
        while !rest.is_empty() {
            let n = file.seek_read(rest, at)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            rest = &mut rest[n..];
            at += n as u64;
        }
        Ok(out)
    }

    fn file(&self) -> io::Result<&File> {
        if let Some(f) = self.file.get() {
            return Ok(f);
        }
        const DELETE_ON_CLOSE: u32 = 0x0400_0000;
        const TEMPORARY: u32 = 0x0000_0100;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = self.dir.join(format!("query-results-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Relaxed)));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .share_mode(0) // nobody else can read the results
            .attributes(TEMPORARY)
            .custom_flags(DELETE_ON_CLOSE)
            .open(path)?;
        // If another thread got here first, its file wins and ours is deleted.
        Ok(self.file.get_or_init(|| f))
    }
}
