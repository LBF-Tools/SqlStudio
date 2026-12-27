//! Finds out what the UI thread is doing while somebody waits for it. Only for
//! `-measure`.

use std::ffi::c_void;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FLAGS, GetThreadContext, RTL_VIRTUAL_UNWIND_HANDLER_TYPE, RtlLookupFunctionEntry, RtlVirtualUnwind,
};
use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleFileNameW, GetModuleHandleExW};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};
use windows::core::PCWSTR;

pub const DEEPEST: usize = 90;

/// A thread that can be looked at from another one.
pub struct Watched(HANDLE);

// SAFETY: a handle may be used by any thread.
unsafe impl Send for Watched {}

impl Watched {
    /// The thread that calls this.
    pub fn this_thread() -> Option<Self> {
        // SAFETY: takes no pointers.
        unsafe {
            let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
            OpenThread(access, false, GetCurrentThreadId()).ok().map(Self)
        }
    }

    /// Time in which the thread itself has worked, in processor cycles.
    pub fn cycles(&self) -> u64 {
        let mut n = 0;
        // SAFETY: a pointer to a local value.
        let _ = unsafe { windows::Win32::System::WindowsProgramming::QueryThreadCycleTime(self.0, &mut n) };
        n
    }

    /// Where the thread is, innermost first. It stands still for some
    /// microseconds.
    pub fn stack(&self) -> ([u64; DEEPEST], usize) {
        /// Windows wants this at an address that 16 divides.
        #[repr(align(16))]
        struct Aligned(CONTEXT);
        const CONTROL_AND_INTEGER: CONTEXT_FLAGS = CONTEXT_FLAGS(0x10_0003);
        let (mut found, mut n) = ([0; DEEPEST], 0);
        let mut c = Aligned(CONTEXT { ContextFlags: CONTROL_AND_INTEGER, ..Default::default() });
        // SAFETY: while the other thread stands still, its stack stays as it is.
        // Nothing here allocates, because it may be holding the lock for that.
        unsafe {
            if SuspendThread(self.0) == u32::MAX {
                return (found, 0);
            }
            if GetThreadContext(self.0, &mut c.0).is_ok() {
                while n < DEEPEST && c.0.Rip != 0 {
                    found[n] = c.0.Rip;
                    n += 1;
                    let mut base = 0;
                    let entry = RtlLookupFunctionEntry(c.0.Rip, &mut base, None);
                    if entry.is_null() {
                        // A function without a frame of its own.
                        c.0.Rip = *(c.0.Rsp as *const u64);
                        c.0.Rsp += 8;
                    } else {
                        let (mut data, mut frame) = (std::ptr::null_mut(), 0);
                        RtlVirtualUnwind(RTL_VIRTUAL_UNWIND_HANDLER_TYPE(0), base, c.0.Rip, entry, &mut c.0, &mut data, &mut frame, None);
                    }
                }
            }
            ResumeThread(self.0);
        }
        (found, n)
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        // SAFETY: it is open, and nothing uses it any more.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Cycles in a millisecond, as Windows counts them.
pub fn cycles_per_millisecond() -> f64 {
    // SAFETY: every processor of 64 bits has this counter.
    let now = || (std::time::Instant::now(), unsafe { std::arch::x86_64::_rdtsc() });
    let (start, a) = now();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let (end, b) = now();
    (b - a) as f64 / ((end - start).as_secs_f64() * 1000.0)
}

/// Puts the calling thread before all others. Only for one that nearly always
/// sleeps.
pub fn go_first() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
    // SAFETY: takes no pointers. If it fails, nothing changes.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
}

/// Time that all processors spent idle and in all, to compare two of them.
pub fn processors() -> (u64, u64) {
    use windows::Win32::Foundation::FILETIME;
    let mut t = [FILETIME::default(); 3];
    let [idle, kernel, user] = &mut t;
    // SAFETY: three local values.
    let _ = unsafe { windows::Win32::System::Threading::GetSystemTimes(Some(idle), Some(kernel), Some(user)) };
    let [idle, kernel, user] = t.map(|t| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime));
    // The time of the kernel includes the idle time.
    (idle, kernel + user)
}

/// `app+0x1234`, or the name of the library.
pub fn place(address: u64) -> String {
    let (mut module, mut own) = (Default::default(), Default::default());
    // SAFETY: with this flag the "name" is only an address, and the buffer is as
    // long as it says.
    unsafe {
        const KEEP_COUNT: u32 = 2;
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | KEEP_COUNT;
        if GetModuleHandleExW(flags, PCWSTR(address as *const u16), &mut module).is_err() {
            return "unknown".into();
        }
        let _ = GetModuleHandleExW(0, PCWSTR::null(), &mut own);
        if module == own {
            return format!("app+{:#x}", address - module.0 as *const c_void as u64);
        }
        let mut name = [0u16; 300];
        let n = GetModuleFileNameW(Some(module), &mut name) as usize;
        String::from_utf16_lossy(&name[..n]).rsplit('\\').next().unwrap_or("").to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn another_thread_can_be_looked_at() {
        let ((tell, told), (stop, stopped)) = (channel(), channel::<()>());
        let other = std::thread::spawn(move || {
            tell.send(Watched::this_thread().unwrap()).unwrap();
            let _ = stopped.recv();
        });
        let w = told.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let (stack, n) = w.stack();
        let places: Vec<String> = stack[..n].iter().map(|a| place(*a)).collect();
        // It waits in Windows, for something this program called.
        assert_eq!(places.first().map(String::as_str), Some("ntdll.dll"), "{places:?}");
        assert!(places.iter().any(|p| p.starts_with("app+0x")), "{places:?}");
        // Waiting is not work.
        let before = w.cycles();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(((w.cycles() - before) as f64) < 5.0 * cycles_per_millisecond());
        // It goes on afterwards.
        stop.send(()).unwrap();
        other.join().unwrap();
    }
}
