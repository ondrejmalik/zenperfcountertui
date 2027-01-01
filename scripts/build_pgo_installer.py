#!/usr/bin/env python3
"""Build a Windows x64-v3 release from two independently trained executables."""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

if __package__:
    from . import build_pgo_release as pgo
    from .check_window import check_binary
else:
    import build_pgo_release as pgo
    from check_window import check_binary

ROOT = pgo.ROOT
PAYLOAD = {"zen2top": "zen2top-windows-x64.exe", "zen2top-window": "zen2top-window.exe"}
SETUP = "zen2top-setup-x64-v3.exe"
ASSETS = (*PAYLOAD.values(), SETUP, "BUILD_INFO.txt")
FLAGS = "-C target-cpu=x86-64-v3"


def version_for(tag: str | None) -> str:
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?", version):
        raise ValueError(f"Unsupported workspace version {version!r}")
    if tag is not None and tag != f"v{version}":
        raise ValueError(f"Release tag must be v{version} for this workspace")
    return version


def find_iscc() -> Path:
    found = shutil.which("ISCC.exe")
    if found:
        return Path(found)
    for var in ("ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"):
        if root := os.environ.get(var):
            base = Path(root) / "Programs" if var == "LOCALAPPDATA" else Path(root)
            for major in (6, 7):
                exe = base / f"Inno Setup {major}" / "ISCC.exe"
                if exe.is_file():
                    return exe
    raise FileNotFoundError("Install Inno Setup 6.3 or later and make ISCC.exe available")


def smoke_test(directory: Path) -> None:
    """Only for a disposable Windows runner. Inno registers its uninstaller under HKCU."""
    if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("Installer smoke test requires an isolated GitHub-hosted runner")
    with tempfile.TemporaryDirectory(prefix="zen2top install ") as temp:
        dest = Path(temp) / "zen2top"
        switches = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]
        try:
            pgo.run_cmd([str(directory / SETUP), *switches, "/NOICONS", "/TASKS=", f"/DIR={dest}"], timeout=180)
            for binary, name in PAYLOAD.items():
                if pgo.sha256_file(dest / f"{binary}.exe") != pgo.sha256_file(directory / name):
                    raise RuntimeError(f"Installed {binary} does not match the optimized binary")
            pgo.run_cmd([str(dest / "zen2top.exe"), "--print-presets"], timeout=30)
        finally:
            uninstaller = dest / "unins000.exe"
            if uninstaller.is_file():
                pgo.run_cmd([str(uninstaller), *switches], timeout=180)
        if any((dest / f"{name}.exe").exists() for name in PAYLOAD):
            raise RuntimeError("Uninstall left a dashboard executable behind")


def package(output: Path, tag: str | None, smoke: bool) -> None:
    version = version_for(tag)
    compiler = find_iscc()
    if not pgo.find_lld_linker():
        raise FileNotFoundError("Release packaging requires rust-lld or lld-link")
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    if os.environ.get("GITHUB_SHA", commit) != commit:
        raise RuntimeError("Checkout does not match the GitHub build commit")
    output = output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    names = (*ASSETS, "SHA256SUMS")
    if any(item.name not in names or not item.is_file() or item.is_symlink() for item in output.iterdir()):
        raise ValueError("Choose an empty output directory or one containing only previous release assets")
    with tempfile.TemporaryDirectory(prefix="zen2top-release-", dir=output.parent) as temp:
        stage = Path(temp)
        info = [f"release-commit={commit}", f"version={version}", f"target={pgo.DEFAULT_TARGET}",
                f"rustflags={FLAGS}", "optimization=PGO,fat-LTO,LLD,ext-TSP"]
        for binary, filename in PAYLOAD.items():
            profile = stage / f"{binary}.profdata"
            exe = pgo.build_release(pgo.DEFAULT_TARGET, FLAGS, False, profile, binary)
            check_binary(exe, gui=binary == "zen2top-window")
            if not profile.stat().st_size:
                raise RuntimeError(f"Missing profile data for {binary}")
            info.append(f"profile-{binary}-sha256={pgo.sha256_file(profile)}")
            shutil.copyfile(exe, stage / filename)
        pgo.run_cmd([str(compiler), f"/DAppVersion={version}", f"/DPayload={stage}",
                     f"/O{stage}", str(ROOT / "installer" / "zen2top.iss")])
        if not (stage / SETUP).stat().st_size:
            raise RuntimeError("Inno Setup produced an empty installer")
        if smoke:
            smoke_test(stage)
        (stage / "BUILD_INFO.txt").write_text("\n".join(info) + "\n", encoding="utf-8")
        (stage / "SHA256SUMS").write_text(
            "".join(f"{pgo.sha256_file(stage / name)}  {name}\n" for name in sorted(ASSETS)),
            encoding="utf-8",
        )
        for name in names:
            (stage / name).replace(output / name)
    print(f"Installer ready at {output / SETUP}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", type=Path, default=ROOT / "dist")
    parser.add_argument("--tag", help="Require a matching vX.Y.Z release tag")
    parser.add_argument("--smoke", action="store_true", help="Install and uninstall on a disposable Actions runner")
    args = parser.parse_args()
    package(args.out_dir, args.tag, args.smoke)


if __name__ == "__main__":
    main()
