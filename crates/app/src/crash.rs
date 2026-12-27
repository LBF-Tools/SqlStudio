//! Writes a report when the program fails. See `local::crash` for what is in it.

use std::ffi::c_void;
use std::path::PathBuf;

pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("APP_COMMIT"), ")");

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, most: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
    fn GetModuleHandleW(name: *const u16) -> usize;
    fn SetUnhandledExceptionFilter(filter: Option<unsafe extern "system" fn(*const Pointers) -> i32>) -> usize;
}

/// The first fields of what Windows says about an exception.
#[repr(C)]
struct Record {
    code: u32,
    flags: u32,
    inner: usize,
    address: usize,
}

#[repr(C)]
struct Pointers {
    record: *const Record,
    context: usize,
}

static FOLDER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// From now on, failures are written down.
pub fn watch(data: PathBuf) {
    let _ = FOLDER.set(data);
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let message = p
            .payload()
            .downcast_ref::<&str>()
            .map(ToString::to_string)
            .or_else(|| p.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let place = p.location().map(|l| format!("{}:{}", short(l.file()), l.line())).unwrap_or_default();
        report(&format!("{}\nat {place}", local::crash::scrub(&message)));
        usual(p);
    }));
    // SAFETY: the function lives as long as the program.
    unsafe { SetUnhandledExceptionFilter(Some(broken)) };
}

/// For failures below Rust, such as in a graphics driver.
unsafe extern "system" fn broken(p: *const Pointers) -> i32 {
    // SAFETY: Windows passes valid pointers here.
    let (code, address) = unsafe { ((*(*p).record).code, (*(*p).record).address) };
    report(&format!("Windows exception {code:#010x}\nat {}", place(address)));
    0 // Windows goes on as usual.
}

fn report(what: &str) {
    let Some(data) = FOLDER.get() else { return };
    let mut frames = [std::ptr::null_mut(); 60];
    // SAFETY: the array is as long as it is said to be.
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let stack: Vec<String> = frames[..usize::from(n)].iter().map(|f| place(*f as usize)).collect();
    let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
    let text = format!(
        "{} {VERSION}\n\n{what}\nthread: {thread}\n\nstack:\n{}\n\nThis report was written on this computer and was not sent to anyone.\nIt has no queries, results or passwords in it.\n",
        crate::APP_NAME,
        stack.join("\n")
    );
    let _ = local::crash::write(data, &text);
}

/// An address as an offset in the program, which the symbols of that version
/// turn into a line of code. Others belong to Windows.
fn place(address: usize) -> String {
    // SAFETY: no name means the program itself.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) };
    match address.checked_sub(base) {
        Some(offset) if offset < 0x1000_0000 => format!("app+{offset:#x}"),
        _ => "outside".into(),
    }
}

/// Without the folders of whoever built it.
fn short(file: &str) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    parts[parts.len().saturating_sub(4)..].join("/")
}
