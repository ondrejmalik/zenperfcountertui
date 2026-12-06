//! Process-local console interrupt handler for non-interactive streaming.
use std::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

// SAFETY: Signature matches PHANDLER_ROUTINE and SetConsoleCtrlHandler.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
}

extern "system" fn handle(event: u32) -> i32 {
    match event {
        0 | 1 => {
            // CTRL_C_EVENT or CTRL_BREAK_EVENT
            STOP.store(true, Ordering::Release);
            1
        }
        _ => 0,
    }
}

/// Installs a Ctrl+C / Ctrl+Break handler until dropped; the callback only
/// touches a static atomic, so the control thread never blocks or calls Rust IO.
pub struct ConsoleStop {
    _private: (),
}

impl ConsoleStop {
    pub fn new() -> anyhow::Result<Self> {
        anyhow::ensure!(
            ACTIVE
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "console interrupt handler already installed"
        );
        STOP.store(false, Ordering::Release);
        // SAFETY: The callback is a static function with the expected Windows ABI.
        if unsafe { SetConsoleCtrlHandler(Some(handle), 1) } == 0 {
            ACTIVE.store(false, Ordering::Release);
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self { _private: () })
    }

    pub fn requested(&self) -> bool {
        STOP.load(Ordering::Acquire)
    }
}

impl Drop for ConsoleStop {
    fn drop(&mut self) {
        // SAFETY: This guard owns the registration of the static callback.
        let removed = unsafe { SetConsoleCtrlHandler(Some(handle), 0) };
        if removed != 0 {
            ACTIVE.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handler_only_consumes_console_interrupts() {
        STOP.store(false, Ordering::Release);
        assert_eq!(handle(2), 0); // close event retains the OS default
        assert!(!STOP.load(Ordering::Acquire));
        assert_eq!(handle(0), 1);
        assert!(STOP.load(Ordering::Acquire));
        STOP.store(false, Ordering::Release);
        assert_eq!(handle(1), 1);
        assert!(STOP.swap(false, Ordering::AcqRel));
    }
}
