//! Native Windows telemetry primitives. All handles are owned and closed by RAII.

pub mod handle;
pub mod privileges;
pub mod process;
pub mod threads;
pub mod topology;
