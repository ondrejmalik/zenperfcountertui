//! Real-time zero-PMC Windows ETW profiling (`SampledProfile`, `CSwitch`, `ReadyThread`, `StackWalk`).
//!
//! Uses a private `EVENT_TRACE_SYSTEM_LOGGER_MODE` session (disjoint from
//! `PresentEtwMonitor` and `NT Kernel Logger`) with guaranteed RAII
//! `ControlTraceW(EVENT_TRACE_CONTROL_STOP)` teardown on stop, drop, error, or panic.

pub mod profiler;

pub use profiler::{
    is_kernel_va, next_profiler_session_name, parse_cswitch, parse_image_load, parse_ready_thread,
    parse_sampled_profile, parse_stack_walk, parse_thread_lifecycle, CSwitchEvent, CallTreeNode,
    EtwGuid, EtwProfiler, EtwProfilerConfig, EtwProfilerEngine, EtwProfilerStatus, EtwShared,
    EtwStartError, ImageLoadEvent, ObservedModule, PlatformEtwOps, ProfilerSnapshot,
    RawEventHeader, ReadyThreadEvent, SampledProfileEvent, SessionControlOps, StackWalkEvent,
    ThreadLifecycleEvent, DEFAULT_MAX_NODES, DEFAULT_MAX_PENDING_EVENTS, DEFAULT_MAX_STACK_DEPTH,
    DEFAULT_MAX_TOP_ENTRIES, GUID_IMAGE_LOAD, GUID_PERFINFO, GUID_STACKWALK, GUID_THREAD,
    OPCODE_CSWITCH, OPCODE_IMAGE_DC_END, OPCODE_IMAGE_DC_START, OPCODE_IMAGE_LOAD,
    OPCODE_IMAGE_UNLOAD, OPCODE_READY_THREAD, OPCODE_SAMPLED_PROFILE, OPCODE_STACKWALK,
    OPCODE_THREAD_DC_END, OPCODE_THREAD_DC_START, OPCODE_THREAD_END, OPCODE_THREAD_START,
};
