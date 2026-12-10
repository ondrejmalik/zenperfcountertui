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
