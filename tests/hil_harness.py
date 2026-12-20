#!/usr/bin/env python3
"""HIL report parser, confusion-matrix evaluator, and precision scorer for zen2top."""
from __future__ import annotations

from dataclasses import dataclass, field
import json
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class ScenarioSpec:
    scenario_id: str
    must_fire: tuple[str, ...] = ()
    must_not_fire: tuple[str, ...] = ()
    require_evidence_gate: bool = True


@dataclass(frozen=True)
class ParsedReport:
    schema_version: int
    preset: str
    no_pmu: bool
    calibrated: bool
    sample_count: int
    elapsed_sec: float
    evidence_gate_passed: bool
    evidence_gate_reason: str
    pmc_contention_detected: bool
    pmc_occupants: tuple[str, ...]
    verdict_id: str
    verdict_label: str
    finding_rule_ids: tuple[str, ...]
    hi_md_rule_ids: tuple[str, ...]
    verified_healthy_count: int
    profiler_status: str | None
    present_degraded_reason: str | None
    raw: dict[str, Any]


@dataclass(frozen=True)
class ScenarioEvaluation:
    scenario_id: str
    status: str  # "PASS" | "FAIL" | "BLOCKED"
    true_positives: int
    false_negatives: int
    false_positives: int
    negative_checks: int
    reasons: tuple[str, ...] = field(default_factory=tuple)


def parse_headless_report(payload: str | dict[str, Any]) -> ParsedReport:
    """Parses a schema_version=1 zen2top headless JSON report."""
    data = json.loads(payload) if isinstance(payload, str) else payload
    if not isinstance(data, dict):
        raise ValueError("headless report must be a JSON object")
    meta = data.get("meta")
    advisor = data.get("advisor")
    if not isinstance(meta, dict) or not isinstance(advisor, dict):
        raise ValueError("headless report missing required 'meta' or 'advisor' section")
    schema_version = int(meta.get("schema_version", 0))
    if schema_version != 1:
        raise ValueError(f"unsupported schema_version: {schema_version}")

    contention = meta.get("pmc_contention") or {}
    occupants = tuple(
        f"{o.get('name', 'unknown')} (pid={o.get('pid')})"
        for o in contention.get("occupants", [])
        if isinstance(o, dict)
    )
    findings = advisor.get("findings") or []
    rule_ids = tuple(str(f.get("rule_id", "")) for f in findings if isinstance(f, dict))
    hi_md = tuple(
        str(f.get("rule_id", ""))
        for f in findings
        if isinstance(f, dict) and str(f.get("severity", "")) in ("Hi", "Md")
    )
    present = (data.get("win32_etw") or {}).get("present_etw") or {}
    return ParsedReport(
        schema_version=schema_version,
        preset=str(meta.get("preset", "")),
        no_pmu=bool(meta.get("no_pmu", False)),
        calibrated=bool(meta.get("calibrated", False)),
        sample_count=int(meta.get("sample_count", 0)),
        elapsed_sec=float(meta.get("elapsed_sec", 0.0)),
        evidence_gate_passed=bool(meta.get("evidence_gate_passed", False)),
        evidence_gate_reason=str(meta.get("evidence_gate_reason", "")),
        pmc_contention_detected=bool(contention.get("detected", False)),
        pmc_occupants=occupants,
        verdict_id=str(advisor.get("verdict_id", "")),
        verdict_label=str(advisor.get("verdict_label", "")),
        finding_rule_ids=rule_ids,
        hi_md_rule_ids=hi_md,
        verified_healthy_count=len(advisor.get("verified_healthy") or []),
        profiler_status=meta.get("profiler_status"),
        present_degraded_reason=present.get("degraded_reason"),
        raw=data,
    )


def load_headless_report(path: Path) -> ParsedReport:
    return parse_headless_report(path.read_text(encoding="utf-8"))


def evaluate_contract(
    spec: ScenarioSpec, report: ParsedReport, exit_code: int = 0
) -> ScenarioEvaluation:
    """Evaluates a ParsedReport against a confusion-matrix ScenarioSpec."""
    if exit_code == 3 or report.pmc_contention_detected:
        occ = ", ".join(report.pmc_occupants) or "unknown occupant"
        return ScenarioEvaluation(
            scenario_id=spec.scenario_id,
            status="BLOCKED",
            true_positives=0,
            false_negatives=0,
            false_positives=0,
            negative_checks=0,
            reasons=(f"PMC contention (exit={exit_code}): {occ}",),
        )

    reasons: list[str] = []
    tp = fn = fp = 0
    if exit_code != 0:
        reasons.append(f"unexpected exit_code={exit_code}")
    if spec.require_evidence_gate and not report.evidence_gate_passed:
        reasons.append(f"evidence gate failed: {report.evidence_gate_reason}")
    if not spec.require_evidence_gate and report.evidence_gate_passed:
        reasons.append("expected evidence_gate_passed=False, got True")

    for expected in spec.must_fire:
        if report.verdict_id == expected or expected in report.finding_rule_ids:
            tp += 1
        else:
            fn += 1
            reasons.append(f"missing must_fire '{expected}'")

    for forbidden in spec.must_not_fire:
        if forbidden == "*":
            fired = bool(report.finding_rule_ids)
        elif forbidden == "*HI_MD":
            fired = bool(report.hi_md_rule_ids)
        else:
            fired = report.verdict_id == forbidden or forbidden in report.finding_rule_ids
        if fired:
            fp += 1
            reasons.append(f"false positive: forbidden '{forbidden}' fired")

    return ScenarioEvaluation(
        scenario_id=spec.scenario_id,
        status="PASS" if not reasons else "FAIL",
        true_positives=tp,
        false_negatives=fn,
        false_positives=fp,
        negative_checks=len(spec.must_not_fire),
        reasons=tuple(reasons),
    )


def compute_scorecard(results: list[ScenarioEvaluation]) -> dict[str, Any]:
    passed = sum(1 for r in results if r.status == "PASS")
    failed = sum(1 for r in results if r.status == "FAIL")
    blocked = sum(1 for r in results if r.status == "BLOCKED")
    tp = sum(r.true_positives for r in results)
    fp = sum(r.false_positives for r in results)
    fn = sum(r.false_negatives for r in results)
    neg = sum(r.negative_checks for r in results)
    precision = (tp / (tp + fp) * 100.0) if (tp + fp) > 0 else None
    fpr = (fp / neg * 100.0) if neg > 0 else None
    gate_ok = (
        passed > 0
        and failed == 0
        and blocked == 0
        and (precision is not None and precision >= 95.0)
        and (fpr is not None and fpr <= 5.0)
    )
    return {
        "passed": passed,
        "failed": failed,
        "blocked": blocked,
        "tp": tp,
        "fp": fp,
        "fn": fn,
        "negative_checks": neg,
        "precision_pct": precision,
        "fpr_pct": fpr,
        "verdict_gate": (
            "STATUS: NO FURTHER TESTING NEEDED"
            if gate_ok
            else "STATUS: MORE TESTING NEEDED"
        ),
    }
