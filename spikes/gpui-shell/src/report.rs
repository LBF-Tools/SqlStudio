// Shared: process start -> now, working set, private bytes. Appends to SPIKE_OUT and exits.
#[repr(C)] #[derive(Default)] struct Pmc { cb: u32, faults: u32, peak_ws: usize, ws: usize, a: usize, b: usize, c: usize, d: usize, pagefile: usize, peak_pagefile: usize, private: usize }
#[link(name = "kernel32")] unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessTimes(h: isize, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
    fn GetSystemTimePreciseAsFileTime(t: *mut u64);
    fn K32GetProcessMemoryInfo(h: isize, p: *mut Pmc, cb: u32) -> i32;
}
pub fn done() -> ! {
    unsafe {
        let (mut c, mut e, mut k, mut u, mut now) = (0u64, 0u64, 0u64, 0u64, 0u64);
        GetSystemTimePreciseAsFileTime(&mut now);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        let mut m = Pmc::default(); m.cb = size_of::<Pmc>() as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb);
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(std::env::var("SPIKE_OUT").unwrap()).unwrap();
        writeln!(f, "{},{},{}", (now - c) / 10_000, m.ws / 1048576, m.private / 1048576).unwrap();
        drop(f);
        std::process::exit(0)
    }
}
#[allow(dead_code)] pub const LINE: &str = "SELECT TOP 10 * FROM sys.objects WHERE name = 'x'\n";
