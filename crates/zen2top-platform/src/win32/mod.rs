//! Native Windows telemetry primitives. All handles are owned and closed by RAII.

pub mod gpu;
pub mod handle;
pub mod privileges;
pub mod process;
pub mod sys_perf;
pub mod threads;
pub mod topology;
