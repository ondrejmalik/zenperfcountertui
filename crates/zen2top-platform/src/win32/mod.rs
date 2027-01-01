//! Native Windows telemetry primitives. All handles are owned and closed by RAII.

pub mod console_stop;
pub mod gpu;
pub mod handle;
pub mod io;
pub mod memory;
pub mod modules;
pub mod present_etw;
pub mod privileges;
pub mod process;
pub mod rtss;
mod rtss_singleton_catalog;
pub mod sys_perf;
pub mod threads;
pub mod topology;
pub mod traffic_monitor;
pub mod va_map;

/// Show launch diagnostics even when no console is attached.
pub fn show_startup_error(message: &str) {
    // SAFETY: ABI and parameters match the synchronous Win32 MessageBoxW call.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            owner: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            flags: u32,
        ) -> i32;
    }
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    let caption: Vec<u16> = "zen2top".encode_utf16().chain([0]).collect();
    // SAFETY: Both strings are NUL-terminated and live until the call returns.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), 0x10);
    }
}
