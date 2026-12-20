#!/usr/bin/env python3
"""Headless E2E verification harness for zen2top in an isolated scratch environment."""
from __future__ import annotations

import ctypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

if os.name == "nt":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.test_env import isolated_run, make_scratch_env  # noqa: E402


def build_zen2top() -> Path:
    build_env = os.environ.copy()
    build_env.pop("RUSTFLAGS", None)
    build_env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    res = subprocess.run(
        ["cargo", "build", "--locked", "-p", "zen2top-cli", "--bin", "zen2top"],
        cwd=ROOT,
        env=build_env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if res.returncode != 0:
        sys.stderr.write(res.stdout + "\n" + res.stderr)
        raise SystemExit(res.returncode)
    exe_name = "zen2top.exe" if os.name == "nt" else "zen2top"
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target_dir / "debug" / exe_name
    if not binary.exists():
        raise SystemExit(f"headless_e2e: expected binary not found at {binary}")
    return binary


def run_and_capture(cmd: list[str], timeout_s: float = 15.0) -> tuple[int, str, str]:
    with isolated_run(cmd, prefix="ZEN2TOP") as (sup, _scratch):
        out, err = sup.proc.communicate(timeout=timeout_s)
        return sup.proc.returncode, out, err


def verify_unicode_target(headless: list[str], scratch: Path, env: dict[str, str]) -> None:
    # The process-name selector is global to the host, so concurrent harnesses
    # must use distinct executable basenames as well as scratch directories.
    executable = scratch / f"{scratch.name}-é-測試.exe"
    shutil.copyfile(Path(os.environ["SystemRoot"]) / "System32/ping.exe", executable)
    with subprocess.Popen(
        [str(executable), "-n", "60", "127.0.0.1"],
        cwd=scratch,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW,
    ) as process:
        try:
            for selector in (executable.name, str(process.pid)):
                rc, out, err = run_and_capture(headless + ["--target", selector, "--duration", "1"])
                if rc != 0:
                    raise SystemExit(f"headless_e2e: Unicode target {selector} returned {rc}: {err}")
                target = json.loads(out)["target"]
                if target["name"] != executable.name or target["pid"] != process.pid:
                    raise SystemExit(f"headless_e2e: incorrect Unicode target for {selector}: {target}")
        finally:
            process.terminate()


def verify_launch_affinity(headless: list[str]) -> None:
    # Query the host rather than assuming logical CPU 4 exists in CI.
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = ctypes.c_void_p
    kernel.GetProcessAffinityMask.argtypes = [
        ctypes.c_void_p, ctypes.POINTER(ctypes.c_size_t), ctypes.POINTER(ctypes.c_size_t)
    ]
    kernel.OpenProcess.argtypes = [ctypes.c_uint32, ctypes.c_int, ctypes.c_uint32]
    kernel.OpenProcess.restype = ctypes.c_void_p
    kernel.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
    kernel.WaitForSingleObject.restype = ctypes.c_uint32
    kernel.CloseHandle.argtypes = [ctypes.c_void_p]
    kernel.GetActiveProcessorGroupCount.restype = ctypes.c_uint16
    process_mask, system_mask = ctypes.c_size_t(), ctypes.c_size_t()
    if not kernel.GetProcessAffinityMask(
        kernel.GetCurrentProcess(), ctypes.byref(process_mask), ctypes.byref(system_mask)
    ):
        raise ctypes.WinError(ctypes.get_last_error())
    mask = process_mask.value & -process_mask.value
    if kernel.GetActiveProcessorGroupCount() != 1:
        rc, _, err = run_and_capture(headless + ["--launch", sys.executable, "--affinity", "1", "--", "-c", "raise SystemExit(99)"])
        if rc != 1 or "single Windows processor group" not in err:
            raise SystemExit(f"headless_e2e: multi-group affinity returned {rc}: {err}")
        return
    if not mask:
        raise SystemExit("headless_e2e: host has no allowed affinity bit")
    # The first user code observes the actual affinity; no report inference.
    child_script = (
        "import ctypes, json, os, pathlib, time; "
        "k=ctypes.WinDLL('kernel32'); k.GetCurrentProcess.restype=ctypes.c_void_p; "
        "k.GetProcessAffinityMask.argtypes=[ctypes.c_void_p,ctypes.POINTER(ctypes.c_size_t),ctypes.POINTER(ctypes.c_size_t)]; "
        "p,s=ctypes.c_size_t(),ctypes.c_size_t(); "
        "assert k.GetProcessAffinityMask(k.GetCurrentProcess(),ctypes.byref(p),ctypes.byref(s)); "
        "pathlib.Path('child.tmp').write_text(json.dumps({'pid':os.getpid(),'mask':p.value})); "
        "pathlib.Path('child.tmp').rename('affinity.json'); time.sleep(60)"
    )
    args = headless + ["--duration", "2", "--warmup", "1", "--launch", sys.executable]
    with isolated_run(args + ["--affinity", hex(mask), "--", "-c", child_script]) as (sup, scratch):
        marker = scratch / "affinity.json"
        deadline = time.monotonic() + 10
        while not marker.exists() and sup.proc.poll() is None and time.monotonic() < deadline:
            time.sleep(0.01)
        if not marker.exists():
            sup.stop()
            raise SystemExit("headless_e2e: pinned launch did not execute its first user code")
        observed = json.loads(marker.read_text())
        # Retain the exact process before the capture deadline; the supervisor's
        # job must not be closed before we verify that zen2top itself stopped it.
        handle = kernel.OpenProcess(0x00100000, 0, observed["pid"])
        if not handle:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            out, err = sup.proc.communicate(timeout=15)
            if sup.proc.returncode != 0:
                raise SystemExit(f"headless_e2e: pinned launch failed: {sup.proc.returncode}: {err}")
            target = json.loads(out)["target"]
            if observed["mask"] != mask or target["affinity_mask"] != mask or target["pid"] != observed["pid"]:
                raise SystemExit(f"headless_e2e: incorrect launch affinity: child={observed}, target={target}")
            if kernel.WaitForSingleObject(handle, 0) != 0:
                raise SystemExit("headless_e2e: pinned child was not stopped by zen2top")
        finally:
            kernel.CloseHandle(handle)
    unavailable = (~system_mask.value) & ((1 << (ctypes.sizeof(ctypes.c_size_t) * 8)) - 1)
    if unavailable:
        invalid = unavailable & -unavailable
        with isolated_run(args + ["--affinity", hex(invalid), "--", "-c", child_script]) as (sup, scratch):
            _, err = sup.proc.communicate(timeout=15)
            if sup.proc.returncode != 1 or "unavailable processors" not in err or (scratch / "affinity.json").exists():
                raise SystemExit(f"headless_e2e: unavailable affinity mask returned {sup.proc.returncode}: {err}")


def verify_output_aliases(headless: list[str], scratch: Path, env: dict[str, str]) -> None:
    existing = scratch / "existing.json"
    original = b"original output\n"
    existing.write_bytes(original)
    hardlink = scratch / "hardlink.json"
    os.link(existing, hardlink)
    aliases = [
        ("existing.json", "./existing.json"),
        ("existing.json", "hardlink.json"),
        ("new/capture.json", "./new/capture.json"),
    ]
    if os.name == "nt":
        aliases.append(("new/capture.json", "NEW/CAPTURE.JSON"))
    for baseline, report in aliases:
        result = subprocess.run(
            headless + ["--save-baseline", baseline, "--json-report", report],
            cwd=scratch,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=15,
        )
        if result.returncode != 1 or "resolve to the same file" not in result.stderr:
            raise SystemExit(
                f"headless_e2e: output collision {baseline} / {report} returned "
                f"{result.returncode}: {result.stderr}"
            )
        if existing.read_bytes() != original or (scratch / "new").exists():
            raise SystemExit("headless_e2e: output collision changed a destination")


def verify_launch_aliases(headless: list[str], scratch: Path, env: dict[str, str]) -> None:
    # Never point a destructive regression at the installed executable.
    launch_dir = scratch / "launch-bin"
    launch_dir.mkdir()
    executable = launch_dir / "zen2top-launch-fixture.exe"
    shutil.copyfile(Path(os.environ["SystemRoot"]) / "System32/cmd.exe", executable)
    original = executable.read_bytes()
    alias = scratch / "launch-alias.exe"
    os.link(executable, alias)
    marker = scratch / "launch-marker.txt"
    report = scratch / "launch-report.json"
    launch_env = env.copy()
    launch_env["PATH"] = str(launch_dir) + os.pathsep + env.get("PATH", "")

    def capture(program: str, *outputs: str, command: str = "echo ran>launch-marker.txt") -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            headless + ["--duration", "1", "--warmup", "1", *outputs, "--launch",
                        program, "--", "/d", "/c", command],
            cwd=scratch,
            env=launch_env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=15,
        )

    # Prove the copied executable runs and produces the marker under this setup.
    result = capture(executable.stem, "--json-report", str(report))
    if (result.returncode != 2 or not marker.exists()
            or not json.loads(report.read_text(encoding="utf-8"))["target"]["exited_early"]):
        raise SystemExit(f"headless_e2e: distinct launch report failed: {result.returncode}: {result.stderr}")
    marker.unlink()
    report.unlink()

    # A later PATH entry with the same name is not the launch input.
    shadow_dir = scratch / "later-path"
    shadow_dir.mkdir()
    shadow = shadow_dir / executable.name
    shutil.copyfile(Path(os.environ["SystemRoot"]) / "System32/ping.exe", shadow)
    launch_env["PATH"] = os.pathsep.join((str(launch_dir), str(shadow_dir), env.get("PATH", "")))
    result = capture(executable.name, "--json-report", str(shadow))
    if (result.returncode != 2 or not marker.exists() or executable.read_bytes() != original
            or not json.loads(shadow.read_text(encoding="utf-8"))["target"]["exited_early"]):
        raise SystemExit(f"headless_e2e: PATH precedence changed: {result.returncode}: {result.stderr}")
    marker.unlink()

    cases = [
        (str(executable), "--json-report", str(executable)),
        (str(executable), "--json-report", "./launch-bin/" + executable.name),
        ("./launch-bin/" + executable.name, "--json-report", str(executable)),
        (str(executable), "--json-report", str(alias)),
        (str(executable.with_suffix("")), "--json-report", str(alias)),
        (executable.name, "--json-report", str(alias)),
        (executable.stem, "--json-report", str(executable)),
        (executable.stem, "--save-baseline", str(alias)),
    ]
    for program, flag, output in cases:
        other_output = ["--json-report", str(report)] if flag == "--save-baseline" else []
        result = capture(program, flag, output, *other_output)
        if result.returncode != 1 or f"{flag} " not in result.stderr or "aliases launch executable" not in result.stderr:
            raise SystemExit(
                f"headless_e2e: launch collision {program} / {flag} {output} returned "
                f"{result.returncode}: {result.stderr}"
            )
        if marker.exists() or report.exists() or executable.read_bytes() != original or alias.read_bytes() != original:
            raise SystemExit("headless_e2e: launch collision spawned a child or changed a destination")

    # The child may create a hard link after preflight. Recheck before writing.
    result = capture(
        executable.name, "--json-report", str(report),
        command=f"mklink /H launch-report.json launch-bin\\{executable.name}",
    )
    if (result.returncode != 1 or "aliases launch executable" not in result.stderr
            or not report.exists() or not os.path.samefile(report, executable)
            or executable.read_bytes() != original):
        raise SystemExit(f"headless_e2e: late launch alias was not protected: {result.returncode}: {result.stderr}")


def main() -> int:
    binary = build_zen2top()

    # 1. Verify --print-presets outputs the 8 canonical Zen 2 presets as JSON.
    rc, out, err = run_and_capture([str(binary), "--print-presets"])
    if rc != 0:
        print(f"headless_e2e: --print-presets failed (rc={rc}): {err}", file=sys.stderr)
        return 1
    presets = json.loads(out)
    slugs = [p["slug"] for p in presets]
    expected_slugs = [
        "rtss",
        "kitchen-sink",
        "balanced",
        "tlb-only",
        "mem-ccx-lab",
        "micro-arch",
        "pipeline",
        "backend-6q",
    ]
    if slugs != expected_slugs:
        print(f"headless_e2e: unexpected preset slugs: {slugs}", file=sys.stderr)
        return 1

    # 2. Verify --headless --no-pmu --json-report - emits schema_version 1 JSON and exits 0.
    started = time.monotonic()
    rc2, out2, err2 = run_and_capture(
        [str(binary), "--headless", "--no-pmu", "--preset", "balanced", "--duration", "1", "--json-report", "-"]
    )
    if rc2 != 0:
        print(f"headless_e2e: --headless --no-pmu failed (rc={rc2}): {err2}", file=sys.stderr)
        return 1
    report = json.loads(out2)
    meta = report.get("meta", {})
    if meta.get("schema_version") != 1 or meta.get("no_pmu") is not True:
        print(f"headless_e2e: invalid headless report meta: {meta}", file=sys.stderr)
        return 1
    balanced = next(p for p in presets if p["slug"] == "balanced")
    for field in ("core_pmc_slots", "mux_groups"):
        if meta[field] != balanced[field]:
            raise SystemExit(f"headless_e2e: no-PMU plan differs from --print-presets: {field}: {meta[field]} != {balanced[field]}")
    if any(report["summary"][field] is not None for field in ("l3_hit_pct", "l3_lat_cyc", "l3_lat_ns")):
        raise SystemExit("headless_e2e: no-PMU capture fabricated L3 measurements")
    if time.monotonic() - started < 0.9 or meta["elapsed_sec"] < 0.9:
        raise SystemExit(f"headless_e2e: system-wide capture did not wait: {meta}")
    rc, out, err = run_and_capture(
        [str(binary), "--headless", "--no-pmu", "--preset", "kitchen-sink", "--duration", "1"]
    )
    if rc != 0:
        raise SystemExit(f"headless_e2e: kitchen-sink capture failed: {rc}: {err}")
    kitchen_sink = next(p for p in presets if p["slug"] == "kitchen-sink")
    kitchen_meta = json.loads(out)["meta"]
    for field in ("core_pmc_slots", "mux_groups"):
        if kitchen_meta[field] != kitchen_sink[field]:
            raise SystemExit(f"headless_e2e: kitchen-sink plan differs from --print-presets: {field}")
    for slug in ("pipeline", "backend-6q"):
        plan = next(p for p in presets if p["slug"] == slug)
        if plan["core_pmc_slots"] != 6 or plan["mux_groups"] != 1:
            raise SystemExit(f"headless_e2e: {slug} is not a single-group six-counter plan: {plan}")
    kitchen_summary = json.loads(out)["summary"]
    for section in ("pipeline_stalls", "backend_queues6"):
        if not kitchen_summary.get(section) or any(v is not None for v in kitchen_summary[section].values()):
            raise SystemExit(f"headless_e2e: no-PMU capture fabricated {section} observations")
    if report["summary"]["measurement_elapsed_sec"] != 0:
        raise SystemExit("headless_e2e: no-PMU capture fabricated PMU measurement elapsed time")
    if os.name == "nt":
        if meta["sample_count"] < 1:
            raise SystemExit(f"headless_e2e: Windows --no-pmu did not record measured OS intervals: {meta}")
        avail = set(report["win32_etw"].get("available_metrics", []))
        required_os = {"cpu_usr_pct", "cpu_sys_pct", "free_ram_pct", "commit_pct"}
        if not required_os <= avail:
            raise SystemExit(f"headless_e2e: missing measured Win32 metrics {required_os - avail} in {avail}")
    elif meta["sample_count"] != 0:
        raise SystemExit("headless_e2e: unmeasured wall time was counted as telemetry")

    headless = [str(binary), "--headless", "--no-pmu"]
    # Exercise fractional sampling through the actual CLI and JSON report.
    for interval_ms in (125, 750):
        rc, out, err = run_and_capture(headless + ["--duration", "1", "--interval-ms", str(interval_ms)])
        if rc != 0:
            raise SystemExit(f"headless_e2e: {interval_ms} ms capture failed: {rc}: {err}")
        fast = json.loads(out)
        fast_meta = fast["meta"]
        if fast_meta.get("interval_ms") != interval_ms:
            raise SystemExit(f"headless_e2e: wrong requested sampling interval: {fast_meta}")
        if not 0 <= fast_meta["sample_count"] <= 1000 // interval_ms:
            raise SystemExit(f"headless_e2e: impossible sample count: {fast_meta}")
        if fast["summary"]["measurement_elapsed_sec"] != 0:
            raise SystemExit("headless_e2e: fast no-PMU capture fabricated hardware measurement time")
        if os.name == "nt" and interval_ms == 125 and fast_meta["sample_count"] < 2:
            raise SystemExit(f"headless_e2e: 125 ms capture did not collect multiple OS samples: {fast_meta}")
    for arguments in (
        ["--interval", "2"], ["--interval", "5"], ["--interval", "3"], ["--preset", "bogus"], ["--packs", "branches,"], ["--duration", "0"],
        ["--interval-ms", "0"], ["--interval-ms", "15"], ["--interval-ms", "100"], ["--interval-ms", "2000"], ["--interval-ms", "125", "--interval", "1"],
        ["--affinity", "1"], ["--affinity", "1", "--target", str(os.getpid())],
        *(
            ["--affinity", mask, "--launch", sys.executable]
            for mask in ("0", "0x0", "0x", "0xGG", "18446744073709551616")
        ),
    ):
        rc, _, err = run_and_capture(headless + arguments)
        if rc != 1 or arguments[0] not in err:
            raise SystemExit(f"headless_e2e: invalid arguments {arguments} returned {rc}: {err}")

    if os.name == "nt":
        verify_launch_affinity(headless)
        rc, out, err = run_and_capture(headless + ["--target", "4294967295"])
        if rc != 2 or json.loads(out)["meta"]["evidence_gate_reason"] != "target_unavailable":
            raise SystemExit(f"headless_e2e: missing target returned {rc}: {err}")

        started = time.monotonic()
        rc, out, err = run_and_capture(headless + ["--target", str(os.getpid()), "--duration", "1"])
        if rc != 0 or json.loads(out)["target"]["pid"] != os.getpid():
            raise SystemExit(f"headless_e2e: attach by PID returned {rc}: {err}")
        if time.monotonic() - started < 0.9 or json.loads(out)["meta"]["elapsed_sec"] < 0.9:
            raise SystemExit("headless_e2e: attached capture did not wait")

    with tempfile.TemporaryDirectory(prefix="zen2top-e2e-") as temp_dir:
        env, scratch = make_scratch_env(base_dir=Path(temp_dir))
        verify_output_aliases(headless, scratch, env)
        if os.name == "nt":
            verify_unicode_target(headless, scratch, env)
            verify_launch_aliases(headless, scratch, env)
        config = scratch / "config.toml"
        config.write_text('default_preset = "tlb-only"\n', encoding="utf-8")
        for args, expected in (
            ([], "tlb-only"),
            (["--preset", "rtss"], "rtss"),
            (["--packs", "branches"], "custom"),
        ):
            rc, out, err = run_and_capture(headless + ["--duration", "1", "--config", str(config), *args])
            if rc != 0 or json.loads(out)["meta"]["preset"] != expected:
                raise SystemExit(f"headless_e2e: preset precedence returned {rc}: {err or out}")
        baseline = scratch / "saved.json"
        rc, _, err = run_and_capture(headless + ["--save-baseline", str(baseline)])
        if rc != 1 or baseline.exists() or "without measured PMU counters" not in err:
            raise SystemExit(f"headless_e2e: unmeasured baseline was not rejected: {rc}: {err}")
        baseline.write_text(json.dumps({
            "name": "measured fixture", "sample_count": 10, "elapsed_sec": 10,
            "enabled_packs": ["DcDemand"], "core_pmc_slots": 2, "mux_groups": 1,
            "counters": {"present": ["inst", "aperf"], "cpu_ids": [0], "inst": 100, "aperf": 50},
        }), encoding="utf-8")
        rc, out, err = run_and_capture(headless + ["--duration", "1", "--baseline", str(baseline)])
        if rc != 0 or json.loads(out).get("baseline_diff") is not None:
            raise SystemExit(f"headless_e2e: no-PMU capture fabricated baseline comparison: {err or out}")
        for flag, source in (("--config", config), ("--baseline", baseline)):
            original = source.read_bytes()
            alias = source.with_suffix(".alias")
            os.link(source, alias)
            rc, _, err = run_and_capture(headless + [flag, str(source), "--json-report", str(alias)])
            if rc != 1 or "aliases input" not in err or source.read_bytes() != original:
                raise SystemExit(f"headless_e2e: output overwrote {flag} input: {rc}: {err}")

    rc, _, err = run_and_capture(headless + ["--baseline", "missing.json"])
    if rc != 1 or "missing.json" not in err:
        raise SystemExit(f"headless_e2e: unreadable baseline returned {rc}: {err}")

    child = [sys.executable, "--duration", "2", "--", "-c"]
    command = headless + [
        "--preset", "tlb-only", "--interval", "1", "--json-report", "reports/capture.json",
        "--include-profiler", "--warmup", "1", "--launch",
        *child, "import pathlib, sys, time; pathlib.Path('child.txt').write_text(sys.argv[1]); time.sleep(60)",
        "trailing argument with spaces",
    ]
    started = time.monotonic()
    with isolated_run(command, prefix="ZEN2TOP") as (sup, scratch):
        out, err = sup.proc.communicate(timeout=15)
        if sup.proc.returncode != 0 or out:
            raise SystemExit(f"headless_e2e: file capture returned {sup.proc.returncode}: {err}")
        report = json.loads((scratch / "reports/capture.json").read_text(encoding="utf-8"))
        if not {"meta", "target", "summary", "win32_etw", "advisor"} <= report.keys():
            raise SystemExit(f"headless_e2e: incomplete JSON v1 report: {report.keys()}")
        if report["meta"]["interval_sec"] != 1:
            raise SystemExit(f"headless_e2e: unexpected capture metadata: {report['meta']}")
        if os.name == "nt":
            if report["meta"]["sample_count"] != 2 or report["summary"]["measurement_elapsed_sec"] != 0:
                raise SystemExit(f"headless_e2e: expected 2 measured OS intervals: {report['meta']}")
            avail = set(report["win32_etw"].get("available_metrics", []))
            if not {"cpu_usr_pct", "free_ram_pct", "priority_class"} <= avail:
                raise SystemExit(f"headless_e2e: launched target missing live Win32 metrics: {avail}")
        elif report["meta"]["sample_count"] != 0:
            raise SystemExit(f"headless_e2e: unexpected capture metadata: {report['meta']}")
        if time.monotonic() - started < 2.9 or not 1.9 <= report["meta"]["elapsed_sec"] < 3.0:
            raise SystemExit(f"headless_e2e: launch warmup and capture duration not separated: {report['meta']}")
        if not report["target"]["pid"] or report["target"]["exited_early"]:
            raise SystemExit(f"headless_e2e: unexpected launched target: {report['target']}")
        if (scratch / "child.txt").read_text() != "trailing argument with spaces":
            raise SystemExit("headless_e2e: child did not receive its trailing argument")
        prof_status = report["meta"].get("profiler_status")
        if prof_status == "measured":
            profiler = report.get("profiler")
            if not isinstance(profiler, dict) or not (
                profiler.get("on_cpu_top") or profiler.get("off_cpu_top")
            ):
                raise SystemExit(
                    f"headless_e2e: measured profiler_status missing samples: {profiler!r}"
                )
        elif prof_status == "unavailable_no_samples" or (
            isinstance(prof_status, str) and prof_status.startswith("degraded: ")
        ):
            if "profiler" in report:
                raise SystemExit(
                    f"headless_e2e: non-measured profiler_status ({prof_status}) must omit profiler payload"
                )
        else:
            raise SystemExit(f"headless_e2e: invalid profiler_status: {prof_status!r}")
        if report["summary"]["raw_cumulative_counters"]["present"]:
            raise SystemExit("headless_e2e: no-PMU report claimed measured counters")

    rc, out, err = run_and_capture(headless + ["--launch", *child, "raise SystemExit(0)"])
    if rc != 2 or not json.loads(out)["target"]["exited_early"]:
        raise SystemExit(f"headless_e2e: early child exit returned {rc}: {err}")

    # Verify --calibrate persists calibrated = true into a scratch config and subsequent capture reflects it.
    with tempfile.TemporaryDirectory(prefix="zen2top-cal-") as cal_dir:
        cal_cfg = Path(cal_dir) / "config.toml"
        rc, out, err = run_and_capture(
            [str(binary), "--calibrate", "--config", str(cal_cfg), "--json-report", "-"],
            timeout_s=30.0,
        )
        if rc != 0:
            raise SystemExit(f"headless_e2e: --calibrate failed (rc={rc}): {err}")
        cal_report = json.loads(out)
        if cal_report.get("schema_version") != 1 or cal_report["l1"]["latency_ns"] <= 0:
            raise SystemExit(f"headless_e2e: invalid calibration report: {cal_report}")
        if not cal_cfg.is_file() or "calibrated = true" not in cal_cfg.read_text(encoding="utf-8"):
            raise SystemExit("headless_e2e: --calibrate did not persist calibrated = true")
        rc, out, err = run_and_capture(
            headless + ["--config", str(cal_cfg), "--duration", "1", "--json-report", "-"]
        )
        if rc != 0 or json.loads(out)["meta"]["calibrated"] is not True:
            raise SystemExit(f"headless_e2e: calibrated config not reflected in capture: {rc}: {err or out}")

    print("headless_e2e: PASS (presets and precedence, JSON v1, live Win32 windows, calibration persistence, invalid args, target lifecycle, Unicode lookup on Windows, output and launch aliases, unavailable baseline and profiler evidence).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
