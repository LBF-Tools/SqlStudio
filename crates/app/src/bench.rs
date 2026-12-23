//! Launch measurement for `cargo xtask bench`: `-bench <file>`.

use gpui_kit::Window;
use std::path::PathBuf;

/// Memory figures from Windows. The layout is fixed by the API.
#[repr(C)]
#[derive(Default)]
struct Memory {
    size: u32,
    faults: u32,
    peak_working_set: usize,
    working_set: usize,
    unused: [usize; 4],
    pagefile: usize,
    peak_pagefile: usize,
    private: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> isize;
    fn GetProcessTimes(process: isize, created: *mut u64, exited: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetSystemTimePreciseAsFileTime(now: *mut u64);
    fn K32GetProcessMemoryInfo(process: isize, memory: *mut Memory, size: u32) -> i32;
}

pub fn private_mb() -> usize {
    let mut m = Memory { size: size_of::<Memory>() as u32, ..Default::default() };
    // SAFETY: the pointer is to a local value of the documented size.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.size) };
    m.private >> 20
}

/// Writes "milliseconds since the process started, private MB" once two frames
/// are on screen, then exits.
pub fn after_first_frames(file: PathBuf, window: &mut Window) {
    window.on_next_frame(move |window, _| {
        window.refresh();
        window.on_next_frame(move |_, _| {
            let (mut created, mut now, mut other) = (0u64, 0u64, [0u64; 3]);
            // SAFETY: every pointer is to a local value of the documented size.
            unsafe {
                GetSystemTimePreciseAsFileTime(&mut now);
                let [a, b, c] = &mut other;
                GetProcessTimes(GetCurrentProcess(), &mut created, a, b, c);
            }
            let line = format!("{},{}", now.saturating_sub(created) / 10_000, private_mb());
            let _ = std::fs::write(&file, line);
            std::process::exit(0);
        });
    });
}
