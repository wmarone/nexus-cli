//! Console control events (Ctrl+C, Ctrl+Break, window close).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
};

static FLAG: OnceLock<&'static AtomicBool> = OnceLock::new();

unsafe extern "system" fn handler(event: u32) -> i32 {
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT => {
            if let Some(flag) = FLAG.get() {
                flag.store(true, Ordering::Relaxed);
                return 1; // handled: let the main loop finish its frame and exit
            }
            0
        }
        _ => 0,
    }
}

/// Make Ctrl+C set `flag` instead of killing the process mid-frame.
pub fn install_interrupt_flag(flag: &'static AtomicBool) {
    if FLAG.set(flag).is_ok() {
        unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
    }
}
