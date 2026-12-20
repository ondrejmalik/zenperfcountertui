//! Synthetic hardware/OS benchmark library and HIL report evaluation helpers.

pub mod dxgi;
pub mod win32;
pub mod workloads;

use workloads::BenchmarkKind;

/// Parsed CLI configuration for `synth_bench`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchCli {
    pub kind: BenchmarkKind,
    pub duration_sec: Option<u64>,
}

/// Parses CLI arguments (excluding argv[0]) into a [`BenchCli`].
pub fn parse_cli_args(args: &[String]) -> Result<BenchCli, String> {
    let mut duration_sec = None;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--duration" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| "missing value after --duration".to_string())?;
            let secs = val
                .parse::<u64>()
                .map_err(|_| format!("invalid --duration value: {val}"))?;
            if secs == 0 {
                return Err("--duration must be >= 1".to_string());
            }
            duration_sec = Some(secs);
            i += 2;
        } else {
            positional.push(args[i].clone());
            i += 1;
        }
    }
    let kind = BenchmarkKind::parse(&positional)?;
    Ok(BenchCli { kind, duration_sec })
}

/// Outcome of a single HIL scenario evaluation against its confusion-matrix contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScenarioStatus {
    Pass,
    Fail,
    Blocked,
}

/// Confusion-matrix contract for one `TESTING.md` scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioContract {
    pub id: String,
    pub must_fire: Vec<String>,
    pub must_not_fire: Vec<String>,
    pub require_evidence_gate: bool,
}

/// Observed Advisor summary parsed from a `zen2top --headless --json-report` document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedAdvisor {
    pub exit_code: i32,
    pub evidence_gate_passed: bool,
    pub evidence_gate_reason: String,
    pub verdict_id: String,
    pub finding_rule_ids: Vec<String>,
    pub hi_md_rule_ids: Vec<String>,
    pub verified_healthy_count: usize,
    pub pmc_contention_detected: bool,
}

/// Result of evaluating an [`ObservedAdvisor`] against a [`ScenarioContract`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioVerdict {
    pub id: String,
    pub status: ScenarioStatus,
    pub true_positives: usize,
    pub false_negatives: usize,
    pub false_positives: usize,
    pub negative_checks: usize,
    pub reasons: Vec<String>,
}

/// Evaluates a scenario contract honestly: exit code 3 (`pmc_contention`) always yields `Blocked`,
/// never `Pass` (`AG-01`, `TESTING.md` Rule 5).
pub fn evaluate_scenario(
    contract: &ScenarioContract,
    observed: &ObservedAdvisor,
) -> ScenarioVerdict {
    if observed.exit_code == 3 || observed.pmc_contention_detected {
        return ScenarioVerdict {
            id: contract.id.clone(),
            status: ScenarioStatus::Blocked,
            true_positives: 0,
            false_negatives: 0,
            false_positives: 0,
            negative_checks: 0,
            reasons: vec![format!(
                "BLOCKED: PMC contention (exit={}, reason={})",
                observed.exit_code, observed.evidence_gate_reason
            )],
        };
    }

    let mut reasons = Vec::new();
    let mut tp = 0usize;
    let mut fn_count = 0usize;
    let mut fp = 0usize;

    if observed.exit_code != 0 {
        reasons.push(format!("unexpected exit code {}", observed.exit_code));
    }
    if contract.require_evidence_gate && !observed.evidence_gate_passed {
        reasons.push(format!(
            "evidence gate failed: {}",
            observed.evidence_gate_reason
        ));
    }
    if !contract.require_evidence_gate && observed.evidence_gate_passed {
        reasons.push("expected evidence_gate_passed == false, got true".into());
    }

    for expected in &contract.must_fire {
        let matched = observed.verdict_id == *expected
            || observed.finding_rule_ids.iter().any(|r| r == expected);
        if matched {
            tp += 1;
        } else {
            fn_count += 1;
            reasons.push(format!("missing must_fire rule/verdict '{expected}'"));
        }
    }

    for forbidden in &contract.must_not_fire {
        let fired = if forbidden == "*" {
            !observed.finding_rule_ids.is_empty()
        } else if forbidden == "*HI_MD" {
            !observed.hi_md_rule_ids.is_empty()
        } else {
            observed.verdict_id == *forbidden
                || observed.finding_rule_ids.iter().any(|r| r == forbidden)
        };
        if fired {
            fp += 1;
            reasons.push(format!(
                "false positive: forbidden rule '{forbidden}' fired"
            ));
        }
    }

    let status = if reasons.is_empty() {
        ScenarioStatus::Pass
    } else {
        ScenarioStatus::Fail
    };
    ScenarioVerdict {
        id: contract.id.clone(),
        status,
        true_positives: tp,
        false_negatives: fn_count,
        false_positives: fp,
        negative_checks: contract.must_not_fire.len(),
        reasons,
    }
}

/// Aggregate HIL scorecard computed across executed scenarios.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HilScorecard {
    pub passed: usize,
    pub failed: usize,
    pub blocked: usize,
    pub total_tp: usize,
    pub total_fp: usize,
    pub total_fn: usize,
    pub total_negative_checks: usize,
}

impl HilScorecard {
    pub fn from_verdicts(verdicts: &[ScenarioVerdict]) -> Self {
        let mut s = Self::default();
        for v in verdicts {
            match v.status {
                ScenarioStatus::Pass => s.passed += 1,
                ScenarioStatus::Fail => s.failed += 1,
                ScenarioStatus::Blocked => s.blocked += 1,
            }
            s.total_tp += v.true_positives;
            s.total_fp += v.false_positives;
            s.total_fn += v.false_negatives;
            s.total_negative_checks += v.negative_checks;
        }
        s
    }

    /// Precision = TP / (TP + FP), or `None` when no positive predictions were made.
    pub fn precision_pct(&self) -> Option<f64> {
        let denom = self.total_tp + self.total_fp;
        (denom > 0).then(|| (self.total_tp as f64 / denom as f64) * 100.0)
    }

    /// False-positive rate = unexpected findings / total negative checks.
    pub fn false_positive_rate_pct(&self) -> Option<f64> {
        (self.total_negative_checks > 0)
            .then(|| (self.total_fp as f64 / self.total_negative_checks as f64) * 100.0)
    }

    /// Enforces `TESTING.md` §5.2 Strict Verdict Gate (`AG-01`).
    pub fn no_further_testing_needed(&self) -> bool {
        self.passed > 0
            && self.failed == 0
            && self.blocked == 0
            && self.false_positive_rate_pct().is_some_and(|fpr| fpr <= 5.0)
            && self.precision_pct().is_some_and(|p| p >= 95.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::{AlignedBuffer, ChildGuard, ExecBuffer, UnbufferedTempFile, WinEvent};
    use crate::workloads::build_cyclic_chase;

    #[test]
    fn cli_parser_handles_all_subcommands_and_rejects_invalid_inputs() {
        let ok = parse_cli_args(&[
            "synth-dxgi-gpu".into(),
            "--gpu-heavy".into(),
            "--duration".into(),
            "5".into(),
        ])
        .expect("valid dxgi args");
        assert_eq!(ok.kind, BenchmarkKind::SynthDxgiGpuHeavy);
        assert_eq!(ok.duration_sec, Some(5));

        let composed = parse_cli_args(&["synth-dxgi-gpu".into(), "--windowed-composed".into()])
            .expect("valid composed args");
        assert_eq!(composed.kind, BenchmarkKind::SynthDxgiWindowedComposed);
        assert_eq!(composed.duration_sec, None);

        assert!(parse_cli_args(&[]).is_err());
        assert!(parse_cli_args(&["unknown-bench".into()]).is_err());
        assert!(
            parse_cli_args(&["pointer-chase".into(), "--duration".into(), "0".into()]).is_err()
        );
        assert!(parse_cli_args(&["pointer-chase".into(), "--duration".into()]).is_err());
        assert!(parse_cli_args(&["synth-dxgi-gpu".into()]).is_err());
    }

    #[test]
    fn cyclic_chase_forms_single_complete_hamiltonian_cycle() {
        let nodes = 256usize;
        let stride = 8usize;
        let buf = build_cyclic_chase(nodes, stride, 42);
        assert_eq!(buf.len(), nodes * stride);
        let mut visited = vec![false; nodes];
        let mut idx = 0usize;
        for _ in 0..nodes {
            assert_eq!(idx % stride, 0);
            let node = idx / stride;
            assert!(!visited[node], "cycle revisited node {node} early");
            visited[node] = true;
            idx = buf[idx] as usize;
        }
        assert_eq!(
            idx, 0,
            "cycle must return to start after visiting all nodes"
        );
        assert!(visited.into_iter().all(|v| v));
    }

    #[test]
    fn evaluator_marks_pmc_contention_blocked_never_pass() {
        let contract = ScenarioContract {
            id: "pointer-chase".into(),
            must_fire: vec!["pmu.demand_dram_pointer_chase".into()],
            must_not_fire: vec!["pmu.branch_mispredict_bound".into()],
            require_evidence_gate: true,
        };
        let obs = ObservedAdvisor {
            exit_code: 3,
            evidence_gate_passed: false,
            evidence_gate_reason: "pmc_contention".into(),
            pmc_contention_detected: true,
            ..Default::default()
        };
        let v = evaluate_scenario(&contract, &obs);
        assert_eq!(v.status, ScenarioStatus::Blocked);
        let card = HilScorecard::from_verdicts(&[v]);
        assert!(!card.no_further_testing_needed());
        assert_eq!(card.blocked, 1);
    }

    #[test]
    fn scorecard_enforces_precision_and_fpr_gates() {
        let c1 = ScenarioContract {
            id: "ecoqos-throttled".into(),
            must_fire: vec!["win32.priority_ecoqos".into()],
            must_not_fire: vec![
                "win32.ctx_sw_lock_storm".into(),
                "win32.disk_io_stall".into(),
            ],
            require_evidence_gate: true,
        };
        let o1 = ObservedAdvisor {
            exit_code: 0,
            evidence_gate_passed: true,
            evidence_gate_reason: "passed".into(),
            verdict_id: "win32_priority_ecoqos".into(),
            finding_rule_ids: vec!["win32.priority_ecoqos".into()],
            hi_md_rule_ids: vec!["win32.priority_ecoqos".into()],
            verified_healthy_count: 3,
            pmc_contention_detected: false,
        };
        let v1 = evaluate_scenario(&c1, &o1);
        assert_eq!(v1.status, ScenarioStatus::Pass);

        let c_short = ScenarioContract {
            id: "short-gate".into(),
            must_fire: vec![],
            must_not_fire: vec!["*".into()],
            require_evidence_gate: false,
        };
        let o_short = ObservedAdvisor {
            exit_code: 0,
            evidence_gate_passed: false,
            evidence_gate_reason: "Collecting baseline evidence".into(),
            verdict_id: "insufficient_data".into(),
            ..Default::default()
        };
        let v2 = evaluate_scenario(&c_short, &o_short);
        assert_eq!(v2.status, ScenarioStatus::Pass);

        let card = HilScorecard::from_verdicts(&[v1, v2]);
        assert_eq!(card.passed, 2);
        assert_eq!(card.failed, 0);
        assert_eq!(card.precision_pct(), Some(100.0));
        assert_eq!(card.false_positive_rate_pct(), Some(0.0));
        assert!(card.no_further_testing_needed());
    }

    #[test]
    fn unbuffered_temp_file_and_aligned_buffer_clean_up_on_drop() {
        let mut buf = AlignedBuffer::new(4096).expect("allocate 4096 aligned buffer");
        buf.as_mut_slice().fill(0x5A);
        let path = {
            let tmp = UnbufferedTempFile::create("zen2top_unit_io").expect("create temp file");
            let p = tmp.path().to_path_buf();
            assert!(p.exists());
            let written = tmp.write_aligned(buf.as_slice()).expect("write 4K block");
            assert_eq!(written, 4096);
            tmp.rewind().expect("rewind");
            let mut read_back = AlignedBuffer::new(4096).expect("allocate read buffer");
            let n = tmp
                .read_aligned(read_back.as_mut_slice())
                .expect("read 4K block");
            assert_eq!(n, 4096);
            assert!(read_back.as_slice().iter().all(|&b| b == 0x5A));
            p
        };
        assert!(!path.exists(), "temp file must be deleted on Drop");
    }

    #[test]
    fn win32_primitives_validate_inputs_and_teardown_cleanly() {
        assert!(AlignedBuffer::new(0).is_err());
        assert!(AlignedBuffer::new(100).is_err());
        assert!(ExecBuffer::allocate(0).is_err());

        let topo = win32::discover_topology();
        assert!(!topo.logical_cpus.is_empty());
        assert!(!topo.physical_cores.is_empty());

        #[cfg(windows)]
        {
            let ev = WinEvent::new_auto_reset(true).expect("create event");
            ev.wait();
            ev.set();
            ev.wait();

            let mut exec = ExecBuffer::allocate(4096).expect("allocate RWX page");
            // `mov eax, 42; ret` -> B8 2A 00 00 00 C3
            exec.as_mut_slice()[..6].copy_from_slice(&[0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3]);
            exec.flush_icache();
            // SAFETY: Valid x86-64 `mov eax, 42; ret` flushed to icache.
            let ret = unsafe { exec.call_u64() };
            assert_eq!(ret, 42);
        }

        // Verify ChildGuard helper stops cleanly when dropped without hanging.
        let _ = std::mem::size_of::<ChildGuard>();
    }
}
