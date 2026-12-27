// Minimal fxc.exe stand-in: /nologo /T profile /E entry /Fo out [/O3|/Od /Zi] file
use std::{ffi::{c_void, CString}, ptr};
#[repr(C)] struct Vtbl { qi: usize, addref: usize, release: usize, ptr: unsafe extern "system" fn(*mut Blob) -> *const u8, size: unsafe extern "system" fn(*mut Blob) -> usize }
#[repr(C)] struct Blob { v: *const Vtbl }
type Compile = unsafe extern "system" fn(*const c_void, usize, *const i8, *const c_void, *const c_void, *const i8, *const i8, u32, u32, *mut *mut Blob, *mut *mut Blob) -> i32;
#[link(name = "kernel32")] unsafe extern "system" { fn LoadLibraryA(n: *const i8) -> *mut c_void; fn GetProcAddress(h: *mut c_void, n: *const i8) -> *mut c_void; }
unsafe fn bytes<'a>(b: *mut Blob) -> &'a [u8] { unsafe { std::slice::from_raw_parts(((*(*b).v).ptr)(b), ((*(*b).v).size)(b)) } }
fn main() {
    let (mut t, mut e, mut o, mut f, mut flags) = (String::new(), String::new(), String::new(), String::new(), 0u32);
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() { match x.as_str() { "/nologo" => {} "/T" => t = a.next().unwrap(), "/E" => e = a.next().unwrap(), "/Fo" => o = a.next().unwrap(), "/O3" => flags |= 1 << 15, "/Od" => flags |= 1 << 2, "/Zi" => flags |= 1, _ => f = x } }
    let src = std::fs::read(&f).unwrap();
    let c = |s: &str| CString::new(s).unwrap();
    let (n, e, t) = (c(&f), c(&e), c(&t));
    unsafe {
        let h = LoadLibraryA(c"d3dcompiler_47.dll".as_ptr() as _);
        let p: Compile = std::mem::transmute(GetProcAddress(h, c"D3DCompile".as_ptr() as _));
        let (mut code, mut err) = (ptr::null_mut(), ptr::null_mut());
        let hr = p(src.as_ptr() as _, src.len(), n.as_ptr() as _, ptr::null(), 1 as _, e.as_ptr() as _, t.as_ptr() as _, flags, 0, &mut code, &mut err);
        if hr < 0 { if !err.is_null() { eprintln!("{}", String::from_utf8_lossy(bytes(err))); } eprintln!("hr={hr:x}"); std::process::exit(1) }
        std::fs::write(o, bytes(code)).unwrap();
    }
}
