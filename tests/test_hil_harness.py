#!/usr/bin/env python3
"""Unit tests for HIL report parsing, teardown, and graceful degradation (#99 AC2)."""
from __future__ import annotations

import json
from pathlib import Path
import tempfile
import unittest

from tests.hil_harness import (
    ScenarioSpec,
    compute_scorecard,
    evaluate_contract,
    load_headless_report,
    parse_headless_report,
)


def _base_report(**overrides: object) -> dict:
    report = {
        "meta": {
            "schema_version": 1,
            "preset": "kitchen-sink",
            "no_pmu": False,
            "calibrated": True,
            "sample_count": 30,
            "elapsed_sec": 15.0,
            "evidence_gate_passed": True,
            "evidence_gate_reason": "passed",
            "profiler_status": None,
            "pmc_contention": None,
        },
        "win32_etw": {
            "present_etw": {
                "fps": 0.0,
                "flip_mode": "",
            }
        },
        "advisor": {
            "verdict_id": "win32_only_clear",
            "verdict_label": "No Win32 bottleneck identified",
            "findings": [],
            "verified_healthy": [{"rule_id": "win32.priority_ecoqos"}],
        },
    }
    for k, v in overrides.items():
        if isinstance(v, dict) and isinstance(report.get(k), dict):
            report[k].update(v)
        else:
            report[k] = v
    return report


class HilHarnessTests(unittest.TestCase):
    def test_parse_valid_report_and_reject_invalid_schema(self) -> None:
        raw = _base_report(
            advisor={
                "verdict_id": "win32_priority_ecoqos",
                "verdict_label": "Win32 Priority / EcoQoS Throttling",
                "findings": [
                    {"rule_id": "win32.priority_ecoqos", "severity": "Hi"},
                ],
                "verified_healthy": [{"rule_id": "win32.gpu_bound"}],
            }
        )
        parsed = parse_headless_report(json.dumps(raw))
        self.assertEqual(parsed.schema_version, 1)
        self.assertTrue(parsed.calibrated)
        self.assertEqual(parsed.finding_rule_ids, ("win32.priority_ecoqos",))
        self.assertEqual(parsed.hi_md_rule_ids, ("win32.priority_ecoqos",))

        bad_schema = _base_report(meta={"schema_version": 99})
        with self.assertRaises(ValueError):
            parse_headless_report(bad_schema)
        with self.assertRaises(ValueError):
            parse_headless_report("[]")

    def test_graceful_degradation_on_pmc_contention_and_degraded_etw(self) -> None:
        raw = _base_report(
            meta={
                "evidence_gate_passed": False,
                "evidence_gate_reason": "pmc_contention",
                "profiler_status": "degraded: ERROR_ACCESS_DENIED",
                "pmc_contention": {
                    "detected": True,
                    "occupants": [
                        {"name": "AMDuProfPcm.exe", "pid": 18032},
                    ],
                },
            },
            win32_etw={
                "present_etw": {
                    "degraded_reason": "DXGI provider unavailable",
                }
            },
        )
        parsed = parse_headless_report(raw)
        self.assertTrue(parsed.pmc_contention_detected)
        self.assertEqual(parsed.pmc_occupants, ("AMDuProfPcm.exe (pid=18032)",))
        self.assertEqual(parsed.profiler_status, "degraded: ERROR_ACCESS_DENIED")
        self.assertEqual(parsed.present_degraded_reason, "DXGI provider unavailable")

        spec = ScenarioSpec(
            scenario_id="pointer-chase",
            must_fire=("pmu.demand_dram_pointer_chase",),
            must_not_fire=("pmu.branch_mispredict_bound",),
        )
        ev = evaluate_contract(spec, parsed, exit_code=3)
        self.assertEqual(ev.status, "BLOCKED")
        card = compute_scorecard([ev])
        self.assertEqual(card["blocked"], 1)
        self.assertEqual(card["verdict_gate"], "STATUS: MORE TESTING NEEDED")

    def test_confusion_matrix_precision_and_strict_verdict_gate(self) -> None:
        r_pass = parse_headless_report(
            _base_report(
                advisor={
                    "verdict_id": "win32_ctx_sw_lock_storm",
                    "findings": [{"rule_id": "win32.ctx_sw_lock_storm", "severity": "Md"}],
                    "verified_healthy": [],
                }
            )
        )
        e1 = evaluate_contract(
            ScenarioSpec(
                "ctxsw-storm",
                must_fire=("win32.ctx_sw_lock_storm",),
                must_not_fire=("win32.gpu_bound", "win32.priority_ecoqos"),
            ),
            r_pass,
        )
        self.assertEqual(e1.status, "PASS")

        r_short = parse_headless_report(
            _base_report(
                meta={
                    "sample_count": 5,
                    "evidence_gate_passed": False,
                    "evidence_gate_reason": "Collecting baseline evidence",
                },
                advisor={"verdict_id": "insufficient_data", "findings": [], "verified_healthy": []},
            )
        )
        e2 = evaluate_contract(
            ScenarioSpec("short-gate", must_not_fire=("*",), require_evidence_gate=False),
            r_short,
        )
        self.assertEqual(e2.status, "PASS")

        card = compute_scorecard([e1, e2])
        self.assertEqual(card["precision_pct"], 100.0)
        self.assertEqual(card["fpr_pct"], 0.0)
        self.assertEqual(card["verdict_gate"], "STATUS: NO FURTHER TESTING NEEDED")

    def test_load_report_from_isolated_temp_file_cleans_up(self) -> None:
        with tempfile.TemporaryDirectory(prefix="zen2top-hil-test-") as td:
            p = Path(td) / "report.json"
            p.write_text(json.dumps(_base_report()), encoding="utf-8")
            parsed = load_headless_report(p)
            self.assertEqual(parsed.verdict_id, "win32_only_clear")
        self.assertFalse(p.exists())


if __name__ == "__main__":
    unittest.main()
