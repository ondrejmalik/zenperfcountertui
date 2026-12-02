use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use zen2top_platform::core::HeadlessExitCode;
use zen2top_platform::pmu::contention::{
    apply_confirmed_eviction, classify_occupant, is_critical_os_process, EvictionDecision,
    EvictionExecutor, EvictionPromptState, PmcContentionReport, PmcOccupant, PmcOccupantKind,
};
use zen2top_platform::pmu::{
    BurstKind, BurstRequest, BurstResult, BurstRunner, PmuBackend, PmuCoordinator, PmuSample,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum CallEvent {
    Start,
    Pause,
    Burst,
    Resume,
    Stop,
}

#[derive(Clone, Copy)]
enum ResumeFault {
    PanicPayload,
    ReturnedError,
}

struct PanicsOnDrop;

impl Drop for PanicsOnDrop {
    fn drop(&mut self) {
        std::panic::panic_any(Self);
    }
}

#[derive(Debug)]
struct BrokenResumeError;

impl std::fmt::Display for BrokenResumeError {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("backend error Display");
    }
}

impl std::error::Error for BrokenResumeError {}

impl Drop for BrokenResumeError {
    fn drop(&mut self) {
        panic!("backend error Drop");
    }
}

struct MockPmuBackend {
    running: bool,
    acquired: bool,
    fail_start: bool,
    fail_stop: bool,
    fail_resume: bool,
    fail_pause: bool,
    panic_pause: bool,
    panic_resume: bool,
    resume_fault: Option<ResumeFault>,
    panic_is_running_after_resume: bool,
    panic_next_is_running: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<CallEvent>>>,
}

impl MockPmuBackend {
    fn new(log: Arc<Mutex<Vec<CallEvent>>>) -> Self {
        Self {
            running: false,
            acquired: false,
            fail_start: false,
            fail_stop: false,
            fail_resume: false,
            fail_pause: false,
            panic_pause: false,
            panic_resume: false,
            resume_fault: None,
            panic_is_running_after_resume: false,
            panic_next_is_running: Arc::new(AtomicBool::new(false)),
            log,
        }
    }
}

impl PmuBackend for MockPmuBackend {
    fn start(&mut self) -> anyhow::Result<()> {
        self.acquired = true;
        self.log.lock().expect("log lock").push(CallEvent::Start);
        if self.fail_start {
            return Err(std::io::Error::other("simulated partial start failure").into());
        }
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.log.lock().expect("log lock").push(CallEvent::Stop);
        anyhow::ensure!(!self.fail_stop, "simulated stop failure");
        self.running = false;
        self.acquired = false;
        Ok(())
    }

    fn pause(&mut self) -> anyhow::Result<()> {
        self.running = false;
        self.log.lock().expect("log lock").push(CallEvent::Pause);
        assert!(!self.panic_pause, "simulated pause panic after stopping");
        anyhow::ensure!(!self.fail_pause, "simulated pause failure after stopping");
        Ok(())
    }

    fn resume(&mut self) -> anyhow::Result<()> {
        self.log.lock().expect("log lock").push(CallEvent::Resume);
        assert!(!self.panic_resume, "simulated resume panic");
        match self.resume_fault {
            Some(ResumeFault::PanicPayload) => std::panic::panic_any(PanicsOnDrop),
            Some(ResumeFault::ReturnedError) => return Err(BrokenResumeError.into()),
            None => {}
        }
        if self.fail_resume {
            anyhow::bail!("simulated resume failure");
        }
        self.running = true;
        if self.panic_is_running_after_resume {
            self.panic_next_is_running.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    fn is_running(&self) -> bool {
        assert!(
            !self.panic_next_is_running.swap(false, Ordering::SeqCst),
            "simulated is_running panic"
        );
        self.running
    }

    fn poll_sample(&mut self) -> anyhow::Result<Option<PmuSample>> {
        if !self.running {
            return Ok(None);
        }
        Ok(Some(PmuSample {
            timestamp_ms: 1_000,
            raw_csv_core: Some("core,0,1.25".to_string()),
            raw_csv_l3: None,
            interval_sec: 1,
            interval_ms: None,
        }))
    }
}

enum BurstBehavior {
    Succeed,
    Fail,
    Panic,
}

struct MockBurstRunner {
    behavior: BurstBehavior,
    log: Arc<Mutex<Vec<CallEvent>>>,
}

impl MockBurstRunner {
    fn new(behavior: BurstBehavior, log: Arc<Mutex<Vec<CallEvent>>>) -> Self {
        Self { behavior, log }
    }
}

impl BurstRunner for MockBurstRunner {
    fn run_burst(&mut self, req: &BurstRequest) -> anyhow::Result<BurstResult> {
        self.log.lock().expect("log lock").push(CallEvent::Burst);
        match self.behavior {
            BurstBehavior::Succeed => Ok(BurstResult {
                kind: req.kind,
                sample_count: 42,
                summary: "burst ok".to_string(),
            }),
            BurstBehavior::Fail => anyhow::bail!("simulated burst failure"),
            BurstBehavior::Panic => panic!("simulated burst panic"),
        }
    }
}

struct ArmingPanicRunner {
    panic_next_is_running: Option<Arc<AtomicBool>>,
    log: Arc<Mutex<Vec<CallEvent>>>,
}

impl BurstRunner for ArmingPanicRunner {
    fn run_burst(&mut self, _req: &BurstRequest) -> anyhow::Result<BurstResult> {
        self.log.lock().expect("log lock").push(CallEvent::Burst);
        if let Some(panic_next_is_running) = &self.panic_next_is_running {
            panic_next_is_running.store(true, Ordering::SeqCst);
        }
        panic!("simulated primary burst panic");
    }
}

struct MockEvictionExecutor {
    evicted: Vec<String>,
}

impl MockEvictionExecutor {
    fn new() -> Self {
        Self {
            evicted: Vec::new(),
        }
    }
}

impl EvictionExecutor for MockEvictionExecutor {
    fn evict_occupant(&mut self, occupant: &PmcOccupant) -> anyhow::Result<()> {
        self.evicted.push(occupant.name.clone());
        Ok(())
    }
}

fn sample_burst_request() -> BurstRequest {
    BurstRequest {
        kind: BurstKind::IbsOp,
        pid: Some(1234),
        duration_sec: 3,
    }
}

#[test]
fn partial_start_failure_stops_even_when_backend_is_not_running() {
    for fail_stop in [false, true] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut backend = MockPmuBackend::new(Arc::clone(&log));
        backend.fail_start = true;
        backend.fail_stop = fail_stop;
        let mut coordinator = PmuCoordinator::new(backend);

        let error = coordinator.start().unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().to_string(),
            "simulated partial start failure"
        );
        assert_eq!(
            format!("{error:#}").contains("simulated stop failure"),
            fail_stop
        );
        assert_eq!(
            coordinator.last_stop_error(),
            fail_stop.then_some("simulated stop failure")
        );
        assert!(!coordinator.backend().is_running());
        assert_eq!(coordinator.backend().acquired, fail_stop);
        assert_eq!(*log.lock().unwrap(), [CallEvent::Start, CallEvent::Stop]);
    }
}

#[test]
fn coordinated_burst_pauses_runs_and_resumes_without_overlap() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut coordinator = PmuCoordinator::new(MockPmuBackend::new(Arc::clone(&log)));
    let mut runner = MockBurstRunner::new(BurstBehavior::Succeed, Arc::clone(&log));

    coordinator.start().expect("start should succeed");
    let result = coordinator
        .run_coordinated_burst(&mut runner, &sample_burst_request())
        .expect("burst should succeed");
    assert_eq!(result.sample_count, 42);
    assert!(!coordinator.is_burst_active());
    assert!(coordinator.backend().is_running());

    coordinator.stop().expect("stop should succeed");

    let events = log.lock().expect("log lock").clone();
    assert_eq!(
        events,
        vec![
            CallEvent::Start,
            CallEvent::Pause,
            CallEvent::Burst,
            CallEvent::Resume,
            CallEvent::Stop,
        ]
    );
}

#[test]
fn coordinated_burst_resumes_after_error() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut coordinator = PmuCoordinator::new(MockPmuBackend::new(Arc::clone(&log)));
    let mut runner = MockBurstRunner::new(BurstBehavior::Fail, Arc::clone(&log));

    coordinator.start().expect("start should succeed");
    let err = coordinator
        .run_coordinated_burst(&mut runner, &sample_burst_request())
        .expect_err("burst error should propagate");
    assert!(err.to_string().contains("simulated burst failure"));
    assert!(!coordinator.is_burst_active());
    assert!(coordinator.backend().is_running());

    let events = log.lock().expect("log lock").clone();
    assert_eq!(
        events,
        vec![
            CallEvent::Start,
            CallEvent::Pause,
            CallEvent::Burst,
            CallEvent::Resume,
        ]
    );
}

#[test]
fn coordinated_burst_resumes_after_panic_unwind() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut coordinator = PmuCoordinator::new(MockPmuBackend::new(Arc::clone(&log)));
    let mut runner = MockBurstRunner::new(BurstBehavior::Panic, Arc::clone(&log));

    coordinator.start().expect("start should succeed");

    let panic_result = catch_unwind(AssertUnwindSafe(|| {
        let _ = coordinator.run_coordinated_burst(&mut runner, &sample_burst_request());
    }));
    assert!(panic_result.is_err(), "burst panic should unwind");
    assert!(!coordinator.is_burst_active());
    assert!(coordinator.backend().is_running());

    let events = log.lock().expect("log lock").clone();
    assert_eq!(
        events,
        vec![
            CallEvent::Start,
            CallEvent::Pause,
            CallEvent::Burst,
            CallEvent::Resume,
        ]
    );
}

#[test]
fn failed_resume_is_reported_even_if_burst_succeeded_or_also_failed() {
    for behavior in [BurstBehavior::Succeed, BurstBehavior::Fail] {
        let burst_failed = matches!(behavior, BurstBehavior::Fail);
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut backend = MockPmuBackend::new(Arc::clone(&log));
        backend.fail_resume = true;
        let mut coordinator = PmuCoordinator::new(backend);
        coordinator.start().unwrap();
        let mut runner = MockBurstRunner::new(behavior, Arc::clone(&log));
        let error = coordinator
            .run_coordinated_burst(&mut runner, &sample_burst_request())
            .expect_err("resume failure must never be reported as burst success");
        let message = format!("{error:#}");
        assert!(message.contains("simulated resume failure"));
        assert_eq!(message.contains("simulated burst failure"), burst_failed);
        let resume_error = coordinator
            .last_resume_error()
            .expect("resume failure should be retained");
        assert!(resume_error.contains("resume call failed"));
        assert!(resume_error.contains("simulated resume failure"));
        assert!(!coordinator.backend().is_running());
        assert!(!coordinator.is_burst_active());
        assert_eq!(
            *log.lock().unwrap(),
            [
                CallEvent::Start,
                CallEvent::Pause,
                CallEvent::Burst,
                CallEvent::Resume
            ]
        );
    }
}

#[test]
fn failed_resume_during_unwind_is_observable() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut backend = MockPmuBackend::new(Arc::clone(&log));
    backend.fail_resume = true;
    let mut coordinator = PmuCoordinator::new(backend);
    coordinator.start().unwrap();
    let mut runner = MockBurstRunner::new(BurstBehavior::Panic, log);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _ = coordinator.run_coordinated_burst(&mut runner, &sample_burst_request());
    }))
    .is_err());
    let resume_error = coordinator
        .last_resume_error()
        .expect("resume failure during unwind should be retained");
    assert!(resume_error.contains("resume call failed"));
    assert!(resume_error.contains("simulated resume failure"));
    assert!(!coordinator.is_burst_active());
}

#[test]
fn resume_guard_contains_backend_panics_during_primary_unwind() {
    #[derive(Clone, Copy)]
    enum PanicPhase {
        PreResumeStateCheck,
        ResumeCall,
        PostResumeStateCheck,
    }

    for phase in [
        PanicPhase::PreResumeStateCheck,
        PanicPhase::ResumeCall,
        PanicPhase::PostResumeStateCheck,
    ] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let panic_next_is_running = Arc::new(AtomicBool::new(false));
        let mut backend = MockPmuBackend::new(Arc::clone(&log));
        backend.panic_next_is_running = Arc::clone(&panic_next_is_running);
        backend.panic_resume = matches!(phase, PanicPhase::ResumeCall);
        backend.panic_is_running_after_resume = matches!(phase, PanicPhase::PostResumeStateCheck);
        let mut coordinator = PmuCoordinator::new(backend);
        coordinator.start().unwrap();
        let mut runner = ArmingPanicRunner {
            panic_next_is_running: matches!(phase, PanicPhase::PreResumeStateCheck)
                .then(|| Arc::clone(&panic_next_is_running)),
            log: Arc::clone(&log),
        };

        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = coordinator.run_coordinated_burst(&mut runner, &sample_burst_request());
        }))
        .expect_err("the original burst panic must remain observable");
        assert_eq!(
            panic.downcast_ref::<&str>().copied(),
            Some("simulated primary burst panic")
        );

        let resume_error = coordinator
            .last_resume_error()
            .expect("cleanup panic should be retained on the coordinator");
        match phase {
            PanicPhase::PreResumeStateCheck => {
                assert!(resume_error.contains("pre-resume state check panicked"));
                assert!(!coordinator.backend().running);
                assert_eq!(
                    *log.lock().unwrap(),
                    [CallEvent::Start, CallEvent::Pause, CallEvent::Burst]
                );
            }
            PanicPhase::ResumeCall => {
                assert!(resume_error.contains("resume call panicked"));
                assert!(!coordinator.backend().running);
                assert_eq!(
                    *log.lock().unwrap(),
                    [
                        CallEvent::Start,
                        CallEvent::Pause,
                        CallEvent::Burst,
                        CallEvent::Resume
                    ]
                );
            }
            PanicPhase::PostResumeStateCheck => {
                assert!(resume_error.contains("post-resume state check panicked"));
                assert!(coordinator.backend().running);
                assert_eq!(
                    *log.lock().unwrap(),
                    [
                        CallEvent::Start,
                        CallEvent::Pause,
                        CallEvent::Burst,
                        CallEvent::Resume
                    ]
                );
            }
        }
        assert!(!coordinator.is_burst_active());
    }
}

#[test]
fn resume_panic_on_normal_completion_is_returned_to_the_caller() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut backend = MockPmuBackend::new(Arc::clone(&log));
    backend.panic_resume = true;
    let mut coordinator = PmuCoordinator::new(backend);
    coordinator.start().unwrap();
    let mut runner = MockBurstRunner::new(BurstBehavior::Succeed, Arc::clone(&log));

    let error = coordinator
        .run_coordinated_burst(&mut runner, &sample_burst_request())
        .expect_err("a caught resume panic must remain an observable failure");
    assert!(format!("{error:#}").contains("resume call panicked"));
    assert!(coordinator
        .last_resume_error()
        .expect("resume panic should be retained")
        .contains("resume call panicked"));
    assert!(!coordinator.backend().is_running());
    assert!(!coordinator.is_burst_active());
    assert_eq!(
        *log.lock().unwrap(),
        [
            CallEvent::Start,
            CallEvent::Pause,
            CallEvent::Burst,
            CallEvent::Resume
        ]
    );
}

#[test]
fn pathological_resume_failures_stay_inside_cleanup() {
    const CHILD_ENV: &str = "ZEN2TOP_TEST_PMURESUME_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        // A regression can abort during the primary unwind. Keep the test harness alive.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pathological_resume_failures_stay_inside_cleanup",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "cleanup subprocess failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    for fault in [ResumeFault::PanicPayload, ResumeFault::ReturnedError] {
        for primary_panics in [false, true] {
            let log = Arc::new(Mutex::new(Vec::new()));
            let mut backend = MockPmuBackend::new(Arc::clone(&log));
            backend.resume_fault = Some(fault);
            let mut coordinator = PmuCoordinator::new(backend);
            coordinator.start().unwrap();
            let behavior = if primary_panics {
                BurstBehavior::Panic
            } else {
                BurstBehavior::Succeed
            };
            let mut runner = MockBurstRunner::new(behavior, Arc::clone(&log));

            let result = catch_unwind(AssertUnwindSafe(|| {
                coordinator.run_coordinated_burst(&mut runner, &sample_burst_request())
            }));
            let diagnostic = coordinator.last_resume_error().unwrap();
            if primary_panics {
                let primary = result.unwrap_err();
                assert_eq!(
                    primary.downcast_ref::<&str>().copied(),
                    Some("simulated burst panic")
                );
            } else {
                let error = result.unwrap().unwrap_err();
                assert!(format!("{error:#}").contains(diagnostic));
            }

            match fault {
                ResumeFault::PanicPayload => {
                    assert!(diagnostic.contains("resume call panicked: non-string panic payload"));
                }
                ResumeFault::ReturnedError => {
                    assert!(diagnostic.contains("resume call failed"));
                    assert!(diagnostic.contains("backend error formatting panicked"));
                    assert!(diagnostic.contains("backend error disposal panicked"));
                }
            }
            assert!(!coordinator.is_burst_active());
            assert!(!coordinator.backend().is_running());
            assert_eq!(
                *log.lock().unwrap(),
                [
                    CallEvent::Start,
                    CallEvent::Pause,
                    CallEvent::Burst,
                    CallEvent::Resume
                ]
            );
        }
    }
}

#[test]
fn partial_pause_failure_recovers_without_running_burst() {
    for panic_pause in [false, true] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut backend = MockPmuBackend::new(Arc::clone(&log));
        backend.fail_pause = !panic_pause;
        backend.panic_pause = panic_pause;
        let mut coordinator = PmuCoordinator::new(backend);
        coordinator.start().unwrap();
        let mut runner = MockBurstRunner::new(BurstBehavior::Succeed, Arc::clone(&log));
        let result = catch_unwind(AssertUnwindSafe(|| {
            coordinator.run_coordinated_burst(&mut runner, &sample_burst_request())
        }));
        if panic_pause {
            assert!(result.is_err());
        } else {
            assert!(result
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("pause failure"));
        }
        assert!(coordinator.backend().is_running());
        assert!(!coordinator.is_burst_active());
        assert_eq!(
            *log.lock().unwrap(),
            [CallEvent::Start, CallEvent::Pause, CallEvent::Resume]
        );
    }
}

#[test]
fn critical_os_process_detection_handles_paths_and_casing() {
    assert!(is_critical_os_process(r"C:\Windows\System32\svchost.exe"));
    assert!(is_critical_os_process("CSRSS.EXE"));
    assert!(is_critical_os_process("  System  "));
    assert!(is_critical_os_process("lsass.exe"));
    assert!(is_critical_os_process("/Windows/System32/WinInit.exe"));
    assert!(!is_critical_os_process("AMDuProfCLI.exe"));
    assert!(!is_critical_os_process(
        r"C:\Program Files\AMD\AMDuProf\bin\AMDuProfCLI.exe"
    ));
}

#[test]
fn eviction_prompt_defaults_to_no_and_skips_executor() {
    let occupant = classify_occupant(
        PmcOccupantKind::CompetingProcess,
        "AMDuProfCLI.exe",
        Some(4242),
        Some(r"C:\Program Files\AMD\AMDuProf\bin\AMDuProfCLI.exe".to_string()),
        None,
    );
    assert!(occupant.evictable);

    let report = PmcContentionReport {
        detected: true,
        occupants: vec![occupant],
        summary: "PMC counters are occupied by AMDuProfCLI.exe".to_string(),
        remediation: "Stop AMDuProfCLI.exe or confirm eviction.".to_string(),
    };

    let state = EvictionPromptState::new(report);
    assert!(state.is_default_no());
    assert_eq!(state.resolve_interactive(), EvictionDecision::Declined);

    let mut executor = MockEvictionExecutor::new();
    let decision =
        apply_confirmed_eviction(&state, false, &mut executor).expect("apply should succeed");
    assert_eq!(decision, EvictionDecision::Declined);
    assert!(executor.evicted.is_empty());
}

#[test]
fn eviction_prompt_refuses_critical_os_process_even_when_confirmed() {
    let critical = classify_occupant(
        PmcOccupantKind::CompetingProcess,
        "svchost.exe",
        Some(700),
        Some(r"C:\Windows\System32\svchost.exe".to_string()),
        None,
    );
    assert!(!critical.evictable);
    assert!(critical.refusal_reason.is_some());

    let report = PmcContentionReport {
        detected: true,
        occupants: vec![critical],
        summary: "PMC counters are held by svchost.exe".to_string(),
        remediation: "Cannot evict critical OS process.".to_string(),
    };

    let mut state = EvictionPromptState::new(report);
    state.set_confirm(true);
    assert!(!state.is_default_no());
    assert_eq!(
        state.resolve_interactive(),
        EvictionDecision::RefusedCriticalProcess
    );

    let mut executor = MockEvictionExecutor::new();
    let decision =
        apply_confirmed_eviction(&state, false, &mut executor).expect("apply should succeed");
    assert_eq!(decision, EvictionDecision::RefusedCriticalProcess);
    assert!(executor.evicted.is_empty());
}

#[test]
fn headless_contention_never_evicts_and_returns_exit_code_3() {
    let occupant = classify_occupant(
        PmcOccupantKind::CompetingProcess,
        "AMDuProfCLI.exe",
        Some(9001),
        Some(r"C:\Program Files\AMD\AMDuProf\bin\AMDuProfCLI.exe".to_string()),
        None,
    );
    let report = PmcContentionReport {
        detected: true,
        occupants: vec![occupant],
        summary: "PMC hardware occupied in headless mode".to_string(),
        remediation: "Close competing profiler and retry.".to_string(),
    };

    let mut state = EvictionPromptState::new(report);
    state.set_confirm(true);

    let (exit_code, returned_report) = state.resolve_headless();
    assert_eq!(exit_code, HeadlessExitCode::PmcContention);
    assert_eq!(exit_code.as_i32(), 3);
    assert!(returned_report.detected);
    assert_eq!(returned_report.occupants.len(), 1);
    assert_eq!(returned_report.occupants[0].name, "AMDuProfCLI.exe");

    let mut executor = MockEvictionExecutor::new();
    let decision =
        apply_confirmed_eviction(&state, true, &mut executor).expect("apply should succeed");
    assert_eq!(decision, EvictionDecision::HeadlessExitContention);
    assert!(executor.evicted.is_empty());
}
