#!/usr/bin/env python3
"""Capture Zen 2 pipeline proxies for reproducible pinned workload signatures.

Run only when the hardware PMCs are free. The harness does not stop other
collectors. Preserve all raw reports under target/pipeline-smoke; medians are
comparisons, not a proof of exclusive slot attribution. Backend bounds apply
only to the observed AE/FF and AF/08 event subsets; they do not bound total
backend stalls. Compare frontend and mixed for equal instruction footprints
with independent ALU work versus a dependent multiply chain. Fetch L3+ CPI
is modeled L2 instruction-miss pressure, not measured L3 fetch stall cycles.

    python scripts/pipeline_smoke.py --zen2top target/release/zen2top.exe
    python scripts/pipeline_smoke.py --build-only
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import math
import os
from pathlib import Path
import statistics
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
MODES = ("alu", "frontend", "mixed", "serial", "l3", "l3-mlp", "dram", "dram-mlp",
         "branch-predictable", "branch", "idle")
SOURCE = ROOT / "docs" / "benchmarks" / "pipeline-smoke.rs"
FIELDS = {
    "ipc": ("ipc",),
    "actual_cpi": ("actual_cpi",),
    "frontend_pct": ("pipeline_stalls", "frontend_pct"),
    "backend_partial_lower_pct": ("pipeline_stalls", "backend_lower_pct"),
    "backend_partial_upper_pct": ("pipeline_stalls", "backend_upper_pct"),
    "backend_ae_pct": ("pipeline_stalls", "backend_ae_pct"),
    "backend_af_pct": ("pipeline_stalls", "backend_af_pct"),
    "speculation_ops_pct": ("pipeline_stalls", "speculation_ops_pct"),
    "retire_token_pct": ("backend_queues6", "retire_pct"),
    "int_misc_pct": ("backend_queues6", "int_misc_pct"),
    "alu_token_pct": ("backend_queues6", "alu_pct"),
    "fp_sched_pct": ("backend_queues6", "fp_sched_pct"),
    "load_queue_pct": ("backend_queues6", "load_queue_pct"),
    "store_queue_pct": ("backend_queues6", "store_queue_pct"),
    "prf_pct": ("backend_queues6", "prf_pct"),
    "l3_mpki": ("cpi_stack", "l3_hit", "mpki"),
    "fetch_l3_plus_mpki": ("cpi_stack", "l2_ic_l3", "mpki"),
    "fetch_l3_plus_modeled_cpi": ("cpi_stack", "l2_ic_l3", "cpi"),
    "dram_mpki": ("cpi_stack", "dram", "mpki"),
    "branch_mpki": ("cpi_stack", "branch", "mpki"),
    "l3_modeled_cpi": ("cpi_stack", "l3_hit", "cpi"),
    "dram_modeled_cpi": ("cpi_stack", "dram", "cpi"),
    "modeled_cpi": ("cpi_stack", "modeled_cpi"),
    "hidden_ooo_mlp": ("cpi_stack", "hidden_ooo_mlp"),
}


def build(output: Path) -> Path:
    output.mkdir(parents=True, exist_ok=True)
    exe = output / "workload.exe"
    subprocess.run(["rustc", "--edition", "2021", "-C", "opt-level=3", "-C",
                    "target-cpu=znver2", str(SOURCE), "-o", str(exe)], check=True)
    return exe


def ensure_free() -> None:
    if os.name != "nt":
        raise RuntimeError("The live smoke harness requires Windows and AMD uProf.")
    # Refuse even a different zen2top build, since it may be publishing continuously.
    for image in ("zen2top.exe", "AMDuProfPcm.exe"):
        result = subprocess.run(["tasklist", "/FI", f"IMAGENAME eq {image}",
                                 "/FO", "CSV", "/NH"], check=True,
                                capture_output=True, text=True, errors="replace")
        if f'"{image.lower()}"' in result.stdout.lower():
            raise RuntimeError(f"{image} is running; close it normally before this test.")


def nested(summary: dict, path: tuple[str, ...]) -> float | None:
    value = summary
    for key in path:
        if not isinstance(value, dict):
            return None
        if value.get("valid") is False:
            return None
        value = value.get(key)
    if type(value) not in (int, float) or not math.isfinite(value):
        return None
    return float(value)


def extract(report: dict, cpu: int, mode: str) -> dict:
    meta = report["meta"]
    summary = report["summary"]
    raw = summary["raw_cumulative_counters"]
    if meta.get("no_pmu") or meta.get("pmc_contention"):
        raise RuntimeError("PMU collection not available in report")
    if not meta.get("sample_count") or summary["measurement_elapsed_sec"] <= 0:
        raise RuntimeError("No accepted PMU samples in report")
    if raw.get("cpu_ids") != [cpu]:
        raise RuntimeError(f"Expected only logical CPU {cpu}; got {raw.get('cpu_ids')}")
    for section in ("pipeline_stalls", "backend_queues6"):
        if not isinstance(summary.get(section), dict):
            raise RuntimeError(f"Candidate is missing summary.{section}")
    row = {name: nested(summary, path) for name, path in FIELDS.items()}
    # A missing pipeline event must stay missing, including after aggregation.
    if mode != "idle" and row["frontend_pct"] is None:
        raise RuntimeError("No observed frontend proxy for busy workload")
    if mode != "idle" and row["backend_partial_lower_pct"] is None:
        raise RuntimeError("No observed partial backend proxy for busy workload")
    for key, value in row.items():
        if key.endswith("_pct") and value is not None and not 0 <= value <= 100:
            raise RuntimeError(f"Out-of-range {key}: {value}")
    low, high = row["backend_partial_lower_pct"], row["backend_partial_upper_pct"]
    if low is not None and high is not None and low > high:
        raise RuntimeError(f"Invalid partial backend union interval [{low}, {high}]")
    row.update(measurement_sec=summary["measurement_elapsed_sec"],
               sample_count=meta["sample_count"],
               mux_groups=meta["mux_groups"],
               evidence_gate_passed=meta.get("evidence_gate_passed"),
               evidence_gate_reason=meta.get("evidence_gate_reason"),
               raw_cumulative_counters=raw)
    return row


def capture(args, workload: Path, output: Path, mode: str, round_no: int) -> dict:
    ensure_free()
    report_path = output / f"{round_no:02d}-{mode}.json"
    command = [str(args.zen2top), "--headless", "--preset", "kitchen-sink",
               "--launch", str(workload), "--affinity", hex(1 << args.cpu),
               "--warmup", str(args.warmup), "--duration", str(args.duration),
               "--json-report", str(report_path), "--", mode,
               str(args.duration + args.warmup + 30), str(args.cpu)]
    print(f"round={round_no} mode={mode}", flush=True)
    log_path = report_path.with_suffix(".log")
    with log_path.open("w", encoding="utf-8") as log:
        log.write(json.dumps(command) + "\n")
        log.flush()
        subprocess.run(command, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT,
                       check=True, timeout=args.duration + args.warmup + 90)
    try:
        row = extract(json.loads(report_path.read_text(encoding="utf-8")), args.cpu, mode)
    except Exception as error:
        raise RuntimeError(f"Invalid capture: {report_path}: {error}") from error
    row["report"] = report_path.name
    print("  " + " ".join(f"{key}={value:.2f}" if value is not None else f"{key}=N/A"
                          for key, value in row.items() if key in FIELDS), flush=True)
    return row


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zen2top", type=Path, default=ROOT / "target" / "release" / "zen2top.exe")
    parser.add_argument("--output", type=Path, default=ROOT / "target" / "pipeline-smoke")
    parser.add_argument("--cpu", type=int, default=4, help="Logical CPU index (default affinity 0x10)")
    parser.add_argument("--duration", type=int, default=5, help="Measured seconds per signature")
    parser.add_argument("--warmup", type=int, default=1)
    parser.add_argument("--repeat", type=int, default=2)
    parser.add_argument("--mode", action="append", choices=MODES, help="Repeat option to select signatures")
    parser.add_argument("--build-only", action="store_true", help="Compile the workload without touching PMCs")
    args = parser.parse_args()
    if not (0 <= args.cpu < 64 and args.duration >= 2 and args.warmup >= 1 and args.repeat >= 1):
        parser.error("Require CPU 0-63, duration >=2, warmup >=1, repeat >=1")
    args.zen2top = args.zen2top.resolve()
    args.output = args.output.resolve()
    workload = build(args.output)
    print(f"Built {workload}", flush=True)
    if args.build_only:
        return
    ensure_free()
    if not args.zen2top.is_file():
        raise FileNotFoundError(args.zen2top)
    modes = args.mode or MODES
    if len(set(modes)) != len(modes):
        parser.error("Duplicate mode; use --repeat instead")
    timestamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    run_dir = args.output / timestamp
    run_dir.mkdir(exist_ok=False)
    rows = {mode: [] for mode in modes}
    manifest = {
        "timestamp_utc": timestamp, "candidate": str(args.zen2top),
        "candidate_sha256": hashlib.sha256(args.zen2top.read_bytes()).hexdigest(),
        "workload_sha256": hashlib.sha256(workload.read_bytes()).hexdigest(),
        "cpu": args.cpu, "duration": args.duration, "warmup": args.warmup,
        "repeat": args.repeat, "rows": rows, "medians": {},
        "backend_coverage": "Partial union of observed AE/FF and AF/08 subsets; not total backend stalls",
        "fetch_l3_plus": "Modeled L2 instruction-cache miss pressure at assumed L3 latency",
    }
    summary_path = run_dir / "summary.json"
    try:
        for round_no in range(1, args.repeat + 1):
            # Reverse alternating rounds to reduce fixed-order thermal bias.
            for mode in (modes if round_no % 2 else reversed(modes)):
                rows[mode].append(capture(args, workload, run_dir, mode, round_no))
                summary_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    finally:
        for mode, samples in rows.items():
            manifest["medians"][mode] = {
                key: statistics.median(values) if len(values) == len(samples) and values else None
                for key in FIELDS
                for values in [[sample[key] for sample in samples if sample[key] is not None]]
            }
        summary_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
        print(f"Evidence: {summary_path}", flush=True)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Smoke failed: {error}", file=sys.stderr)
        sys.exit(1)
