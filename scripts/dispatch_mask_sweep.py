#!/usr/bin/env python3
"""Probe AE/AF UMasks on pinned workloads using one raw uProf core group.

This never resets PMCs. A failed control aborts the sweep; zeros are reported
only for successfully collected, positive-APERF windows. Bit 7 AF candidates
are isolated, since accepting an encoding is not proof of its semantics.
"""
from __future__ import annotations

import argparse
import csv
import datetime
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import time

from pipeline_smoke import ROOT, build, ensure_free


GROUPS = {
    "control": [(0xAF, 0x08)],
    "af_low": [(0xAF, x) for x in (1, 2, 4, 8, 0x10, 0x20)],
    "af_high": [(0xAF, x) for x in (0x20, 0x40, 0x7F, 0x5F, 0x3F)],
    "ae_low": [(0xAE, x) for x in (1, 2, 4, 8, 0x10, 0x20)],
    "ae_high": [(0xAE, x) for x in (0x40, 0x80, 0xFF)],
    "af_bit7": [(0xAF, 0x80)],
    "af_ff": [(0xAF, 0xFF)],
    "af_bf": [(0xAF, 0xBF)],
}


def name(event: tuple[int, int]) -> str:
    return f"e{event[0]:02x}_{event[1]:02x}"


def config(events: list[tuple[int, int]]) -> str:
    if not 1 <= len(events) <= 6 or len(set(events)) != len(events):
        raise ValueError("a group requires 1-6 distinct counters")
    counters = [("aperf", "0xfffffffe")]
    codes = [f"0x{0x01430000 | (mask << 8) | code:08x}" for code, mask in events]
    counters += [(name(event), code) for event, code in zip(events, codes)]
    codes += ["0x0"] * (6 - len(codes))
    lines = ["Arch, ZN", "Section, dispatch_mask_sweep", f"{', '.join(codes)}, core_group1"]
    lines += [f"Value, v_{key}, core_group1, {code}" for key, code in counters]
    lines += [f"Formula, {key}, {key}, v_{key}" for key, _ in counters]
    return "\n".join(lines) + "\n"


def summarize(report: Path, events: list[tuple[int, int]], interval: int) -> dict:
    with report.open(encoding="utf-8-sig", newline="") as stream:
        rows = list(csv.reader(stream))
    index = next(i for i, row in enumerate(rows) if row and row[0] == "Relative Time(ms)")
    columns = [cell.strip() for cell in rows[index][2:]]
    expected = ["aperf", *(name(e) for e in events)]
    if len(columns) != len(expected) or set(columns) != set(expected):
        raise ValueError(f"unexpected counter columns: {columns}")
    samples = []
    previous = None
    for row in rows[index + 1:]:
        if not row:
            continue
        stamp = int(row[0])
        if previous is None and stamp != 0:
            raise ValueError("missing time origin")
        if previous is not None and stamp < previous:
            raise ValueError("timestamps run backwards")
        if previous is not None and abs(stamp - previous - interval) <= 32:
            if len(row) != len(columns) + 2:
                raise ValueError("incomplete counter row")
            values = dict(zip(columns, map(int, row[2:])))
            if values["aperf"] > 0 and all(0 <= v <= values["aperf"] for v in values.values()):
                samples.append(values)
            else:
                raise ValueError("invalid cycle evidence")
        previous = stamp
    if len(samples) < 2:
        raise ValueError("fewer than two complete intervals")
    cycles = sum(s["aperf"] for s in samples)
    return {"intervals": len(samples), "aperf": cycles, "pct": {
        key: 100 * sum(s[key] for s in samples) / cycles for key in expected[1:]
    }}


def trial(args, workload: Path, directory: Path, mode: str, events: list[tuple[int, int]]) -> dict:
    ensure_free()
    directory.mkdir()
    (directory / "core.ini").write_text(config(events), encoding="ascii")
    log_path = directory / "workload.log"
    with log_path.open("wb") as log:
        child = subprocess.Popen([str(workload), mode, str(args.duration + 30), str(args.cpu)],
                                 stdout=log, stderr=subprocess.STDOUT)
        try:
            deadline = time.monotonic() + 20
            while b"ready mode=" not in log_path.read_bytes():
                if child.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("workload did not become ready")
                time.sleep(0.1)
            cmd = [str(args.uprof), "collect", "--config", "core=./core.ini", "-c", f"core={args.cpu}",
                   "-d", str(args.duration), "-I", "1000", "-T", "--drop-first-sample", "0",
                   "--drop-last-sample", "0", "-P", "0", "-O", "."]
            with (directory / "collector.log").open("wb") as output:
                result = subprocess.run(cmd, cwd=directory, stdout=output, stderr=subprocess.STDOUT,
                                        timeout=args.duration + 30)
            if result.returncode:
                return {"error": f"uProf exited {result.returncode}", "pct": None}
            reports = list(directory.glob(f"AMDuProfPcm-Timeseries_*/report_core_cpu_{args.cpu}.csv"))
            if len(reports) != 1:
                raise RuntimeError("missing or ambiguous CPU report")
            session = json.loads((reports[0].parent / "session.ses").read_text(encoding="utf-8-sig"))
            if session["predefined_values"]["event_sets_per_pmu"]["core"] != 1:
                raise RuntimeError("collector did not use a single core group")
            return summarize(reports[0], events, session["profile"]["log_interval_ms"])
        finally:
            if child.poll() is None:
                child.terminate()
            child.wait(timeout=10)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--uprof", type=Path, default=Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "AMD/AMDuProf/bin/AMDuProfPcm.exe")
    parser.add_argument("--output", type=Path, default=ROOT / "target/dispatch-mask-sweep")
    parser.add_argument("--cpu", type=int, default=4)
    parser.add_argument("--duration", type=int, default=5)
    parser.add_argument("--repeat", type=int, default=2)
    parser.add_argument("--rob-only", action="store_true", help="Compare short and long NOP windows after dependent DRAM loads")
    args = parser.parse_args()
    if not (0 <= args.cpu < 64 and args.duration >= 3 and args.repeat >= 1):
        parser.error("Require CPU 0-63, duration >=3, repeat >=1")
    args.output = args.output.resolve()
    args.uprof = args.uprof.resolve()
    ensure_free()
    if not args.uprof.is_file():
        raise FileNotFoundError(args.uprof)
    workload = build(args.output)
    run = args.output / datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    run.mkdir()
    groups = {"control": GROUPS["control"], "rob": [(0xAF, x) for x in (0x08, 0x10, 0x20, 0x40, 0x7F)] + [(0xAE, 0x01)]} if args.rob_only else GROUPS
    modes = ("rob-small", "rob-large") if args.rob_only else ("alu", "dram")
    results = []
    summary = {"cpu": args.cpu, "duration": args.duration, "results": results, "status": "incomplete"}
    try:
        for group, events in groups.items():
            for repeat in range(1 if group == "control" else args.repeat):
                for mode in (["dram"] if group == "control" else modes if repeat % 2 == 0 else reversed(modes)):
                    label = f"{group}-{repeat + 1}-{mode}"
                    print(label, flush=True)
                    try:
                        evidence = trial(args, workload, run / label, mode, events)
                    except (OSError, ValueError, RuntimeError, KeyError, StopIteration, subprocess.SubprocessError) as error:
                        evidence = {"error": str(error), "pct": None}
                    results.append({"group": group, "mode": mode, "run": repeat + 1, **evidence})
                    if group == "control" and evidence["pct"] is None:
                        summary["status"] = "control_failed"
                        return 1
        summary["status"] = "partial" if any(r["pct"] is None for r in results) else "collected"
        return int(summary["status"] != "collected")
    finally:
        summary["medians"] = {
            group: {mode: {name(e): statistics.median(values) if len(values) == args.repeat else None
                           for e in events for values in [[r["pct"][name(e)] for r in results
                           if r["group"] == group and r["mode"] == mode and r["pct"] is not None]]}
                    for mode in modes}
            for group, events in groups.items() if group != "control"
        }
        (run / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
        print(f"Evidence: {run / 'summary.json'}", flush=True)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, ValueError) as error:
        print(f"Sweep blocked: {error}", file=sys.stderr)
        sys.exit(1)
