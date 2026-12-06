#!/usr/bin/env python3
"""Build a PGO + fat-LTO + lld-link (call-graph sort) + ext-tsp zen2top release binary.

Usage:
    python scripts/build_pgo_release.py
    python scripts/build_pgo_release.py --native
    python scripts/build_pgo_release.py --output dist/zen2top-windows-x64.exe
    python scripts/build_pgo_release.py --no-pgo
"""
from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

if os.name == "nt":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_TARGET = "x86_64-pc-windows-msvc"


def resolve_target_dir() -> Path:
    custom = os.environ.get("CARGO_TARGET_DIR")
    if custom:
        p = Path(custom)
        return p if p.is_absolute() else (ROOT / p).resolve()
    return ROOT / "target"


def rustc_sysroot() -> Path:
    out = subprocess.check_output(["rustc", "--print", "sysroot"], cwd=ROOT, text=True).strip()
    return Path(out)


def rustc_host_triple() -> str:
    out = subprocess.check_output(["rustc", "-vV"], cwd=ROOT, text=True)
    for line in out.splitlines():
        if line.startswith("host:"):
            return line.split(":", 1)[1].strip()
    return DEFAULT_TARGET


def find_lld_linker() -> tuple[Path, bool] | None:
    """Return (linker_path, needs_msvc_flavor) preferring rustc's bundled rust-lld."""
    host = rustc_host_triple()
    rust_lld = rustc_sysroot() / "lib" / "rustlib" / host / "bin" / "rust-lld.exe"
    if rust_lld.is_file():
        # rustc automatically passes `-flavor link` when invoking rust-lld.exe,
        # which works identically for both host build scripts and target crates.
        return (rust_lld, False)
    found = shutil.which("lld-link")
    return (Path(found), True) if found else None


def find_llvm_profdata(target: str) -> Path:
    bundled = rustc_sysroot() / "lib" / "rustlib" / target / "bin" / "llvm-profdata.exe"
    if bundled.is_file():
        return bundled
    found = shutil.which("llvm-profdata")
    if found:
        return Path(found)
    raise FileNotFoundError(
        "llvm-profdata not found. Run `rustup component add llvm-tools`."
    )


def format_size(num_bytes: int) -> str:
    if num_bytes >= 1024 * 1024:
        return f"{num_bytes:,} bytes ({num_bytes / (1024 * 1024):.2f} MiB)"
    if num_bytes >= 1024:
        return f"{num_bytes:,} bytes ({num_bytes / 1024:.1f} KiB)"
    return f"{num_bytes:,} bytes"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def run_cmd(
    cmd: list[str],
    env: dict[str, str] | None = None,
    cwd: Path = ROOT,
    no_window: bool = False,
    timeout: int | None = None,
) -> None:
    print(f"+ {' '.join(cmd)}", flush=True)
    kwargs: dict = {"cwd": cwd, "env": env}
    if no_window and os.name == "nt":
        kwargs["creationflags"] = subprocess.CREATE_NO_WINDOW
    if timeout is not None:
        kwargs["timeout"] = timeout
    res = subprocess.run(cmd, **kwargs)
    if res.returncode != 0:
        raise SystemExit(res.returncode)


def make_build_env(
    target: str,
    rustflags: str,
    lld_linker: tuple[Path, bool] | None,
) -> dict[str, str]:
    env = os.environ.copy()
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    flags = rustflags.strip()
    if lld_linker is not None:
        linker_path, needs_msvc_flavor = lld_linker
        linker_env = f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER"
        env[linker_env] = str(linker_path)
        if needs_msvc_flavor and "linker-flavor" not in flags:
            flags = f"{flags} -C linker-flavor=msvc".strip()
    env["RUSTFLAGS"] = flags
    return env


def make_training_env(scratch: Path) -> dict[str, str]:
    dirs = {
        "ZEN2TOP_HOME": scratch / "zen2top-home",
        "ZEN2TOP_CONFIG_HOME": scratch / "zen2top-config",
        "APPDATA": scratch / "appdata",
        "LOCALAPPDATA": scratch / "localappdata",
        "XDG_DATA_HOME": scratch / "xdg-data",
        "XDG_CONFIG_HOME": scratch / "xdg-config",
    }
    for d in dirs.values():
        d.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    for k, v in dirs.items():
        env[k] = str(v)
    env.update({
        "ZEN2TOP_NO_AUDIO": "1",
        "ZEN2TOP_NO_SELF_UPDATE": "1",
        "ZEN2TOP_TELEMETRY_URL": "off",
        "ZEN2TOP_TEST_LOOPBACK": "1",
    })
    return env


def run_pgo_training(bin_path: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="zen2top-pgo-train-") as tmp_dir:
        tmp_path = Path(tmp_dir)
        train_env = make_training_env(tmp_path)
        workloads: list[list[str]] = [
            [str(bin_path), "--print-presets"],
            [str(bin_path), "--headless", "--no-pmu", "--preset", "balanced", "--duration", "1", "--json-report", str(tmp_path / "balanced.json")],
            [str(bin_path), "--headless", "--no-pmu", "--preset", "kitchen-sink", "--duration", "1", "--json-report", str(tmp_path / "ks.json")],
            [str(bin_path), "--headless", "--no-pmu", "--preset", "full", "--duration", "1", "--json-report", str(tmp_path / "full.json")],
            [str(bin_path), "--help"],
            [str(bin_path), "--version"],
        ]
        for cmd in workloads:
            run_cmd(cmd, env=train_env, cwd=tmp_path, no_window=True, timeout=60)


def build_release(target: str, base_rustflags: str, no_pgo: bool) -> Path:
    target_dir = resolve_target_dir()
    lld_linker = find_lld_linker()
    if lld_linker:
        print(f"Using LLD linker (enables /call-graph-profile-sort): {lld_linker[0]}", flush=True)
    else:
        print("Warning: rust-lld/lld-link not found; falling back to default linker", flush=True)

    exe_name = "zen2top.exe" if ("windows" in target or os.name == "nt") else "zen2top"
    bin_path = target_dir / target / "release" / exe_name
    ext_tsp = "-C llvm-args=-enable-ext-tsp-block-placement=true"

    if no_pgo:
        flags = f"{base_rustflags} {ext_tsp}".strip()
        env = make_build_env(target, flags, lld_linker)
        run_cmd(
            ["cargo", "build", "--release", "--locked", "--target", target, "-p", "zen2top-cli", "--bin", "zen2top"],
            env=env,
        )
    else:
        profdata_bin = find_llvm_profdata(target)
        with tempfile.TemporaryDirectory(prefix="zen2top-pgo-data-") as pgo_tmp:
            pgo_dir = Path(pgo_tmp)
            profraw_dir = pgo_dir / "raw"
            profraw_dir.mkdir(parents=True, exist_ok=True)
            profdata_path = pgo_dir / "merged.profdata"

            print("[PGO 1/3] Building instrumented zen2top binary", flush=True)
            gen_flags = f"{base_rustflags} -C profile-generate={profraw_dir}".strip()
            gen_env = make_build_env(target, gen_flags, lld_linker)
            run_cmd(
                ["cargo", "build", "--release", "--locked", "--target", target, "-p", "zen2top-cli", "--bin", "zen2top"],
                env=gen_env,
            )

            print("[PGO 2/3] Running deterministic zero-focus-steal headless training", flush=True)
            run_pgo_training(bin_path)

            raw_files = sorted(profraw_dir.glob("*.profraw"))
            if not raw_files:
                raise RuntimeError(f"No .profraw files produced in {profraw_dir}")
            run_cmd([str(profdata_bin), "merge", "-o", str(profdata_path), *(str(p) for p in raw_files)])
            print(f"Merged PGO profile: {format_size(profdata_path.stat().st_size)}", flush=True)

            print("[PGO 3/3] Building final PGO + fat-LTO + lld-link + ext-tsp binary", flush=True)
            use_flags = f"{base_rustflags} -C profile-use={profdata_path} {ext_tsp}".strip()
            use_env = make_build_env(target, use_flags, lld_linker)
            run_cmd(
                ["cargo", "build", "--release", "--locked", "--target", target, "-p", "zen2top-cli", "--bin", "zen2top"],
                env=use_env,
            )

    if not bin_path.is_file():
        raise FileNotFoundError(f"Built binary not found at {bin_path}")
    print(f"Binary ready: {bin_path} ({format_size(bin_path.stat().st_size)})", flush=True)
    print(f"  SHA256: {sha256_file(bin_path)}", flush=True)
    return bin_path


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", default=DEFAULT_TARGET, help=f"Rust target triple (default: {DEFAULT_TARGET})")
    parser.add_argument(
        "--rustflags",
        default=None,
        help="Override base RUSTFLAGS (default: -C target-cpu=x86-64-v3, or -C target-cpu=native with --native)",
    )
    parser.add_argument("--native", action="store_true", help="Target host CPU (-C target-cpu=native)")
    parser.add_argument("--no-pgo", action="store_true", help="Skip PGO instrumentation/training pass")
    parser.add_argument("--output", default=None, help="Optional destination path to copy the final binary")
    args = parser.parse_args()

    if args.rustflags is not None:
        base_rustflags = args.rustflags
    elif args.native:
        base_rustflags = "-C target-cpu=native"
    else:
        base_rustflags = "-C target-cpu=x86-64-v3"

    bin_path = build_release(target=args.target, base_rustflags=base_rustflags, no_pgo=args.no_pgo)
    if args.output:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(bin_path, out_path)
        print(f"Copied to: {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
