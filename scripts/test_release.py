"""Portable checks for the two PGO builds and installer/publisher contract."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

from scripts import build_pgo_installer as installer
from scripts import build_pgo_release as pgo


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="release test ")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.out = self.root / "dist"

    def test_pgo_phases_use_the_same_feature_set_and_only_final_uses_profile(self):
        for binary in installer.PAYLOAD:
            phases = []
            dest = self.root / pgo.DEFAULT_TARGET / "release" / f"{binary}.exe"
            dest.parent.mkdir(parents=True, exist_ok=True)

            def tool(cmd, env=None, **_):
                if cmd[0] == "cargo":
                    phases.append((cmd.copy(), env["CARGO_ENCODED_RUSTFLAGS"]))
                    dest.write_bytes(b"test")
                elif cmd[1] == "merge":
                    Path(cmd[cmd.index("-o") + 1]).write_bytes(b"merged")

            with patch.object(pgo, "find_lld_linker", return_value=(Path("rust-lld.exe"), False)), \
                    patch.object(pgo, "find_llvm_profdata", return_value=Path("llvm-profdata")), \
                    patch.object(pgo, "resolve_target_dir", return_value=self.root), \
                    patch.object(pgo, "run_cmd", side_effect=tool), \
                    patch.object(pgo, "run_pgo_training", return_value=[Path("test.profraw")]) as replay, \
                    contextlib.redirect_stdout(io.StringIO()):
                path = pgo.build_release(pgo.DEFAULT_TARGET, installer.FLAGS, False, None, binary)
            self.assertEqual(path, dest)
            self.assertEqual(replay.call_args.args[0], dest)
            (generate, gen_flags), (optimize, use_flags) = phases
            self.assertEqual(generate, optimize)
            self.assertIn(binary, generate)
            self.assertEqual("window" in generate, binary == "zen2top-window")
            self.assertIn("profile-generate=", gen_flags)
            self.assertIn("zen2top_pgo_training", gen_flags)
            self.assertNotIn("zen2top_pgo_training", use_flags)
            self.assertIn("profile-use=", use_flags)
            self.assertIn("enable-ext-tsp-block-placement=true", use_flags)

    def test_each_binary_must_produce_its_own_workload_profiles(self):
        for binary, expected in [
            ("zen2top", ["tui", "overlay", "headless", "attached"]),
            ("zen2top-window", ["window"]),
        ]:
            scenarios = []
            raw = self.root / binary
            raw.mkdir()

            def simulate(cmd, env, **_):
                profile = Path(env["LLVM_PROFILE_FILE"].replace("%p", "42"))
                profile.write_bytes(b"test profile")
                name = profile.stem.split("-")[0]
                scenarios.append(name)
                if name in ("headless", "attached"):
                    self.assertIn("--no-pmu", cmd)
                    self.assertNotIn("ZEN2TOP_PGO_SCENARIO", env)
                    Path(cmd[cmd.index("--json-report") + 1]).write_text(json.dumps({"meta": {"sample_count": 2}}))
                else:
                    self.assertEqual(env["ZEN2TOP_PGO_SCENARIO"], name)

            with patch.object(pgo, "run_cmd", side_effect=simulate), contextlib.redirect_stdout(io.StringIO()):
                files = pgo.run_pgo_training(Path(binary + ".exe"), raw)
            self.assertEqual(scenarios, expected)
            self.assertEqual(len(files), len(expected))

    def test_missing_window_profile_stops_release(self):
        with patch.object(pgo, "run_cmd"), self.assertRaisesRegex(RuntimeError, "window"):
            pgo.run_pgo_training(Path("zen2top-window.exe"), self.root)

    def test_release_bundle_and_iss_contain_both_optimized_binaries(self):
        built = []

        def build(target, flags, no_pgo, profile, binary):
            self.assertEqual(target, pgo.DEFAULT_TARGET)
            self.assertEqual(flags, "-C target-cpu=x86-64-v3")
            self.assertFalse(no_pgo)
            built.append(binary)
            profile.write_bytes(binary.encode())
            pe = bytearray(160)
            pe[:2] = b"MZ"
            struct.pack_into("<I", pe, 60, 64)
            struct.pack_into("<4sH", pe, 64, b"PE\0\0", 0x8664)
            struct.pack_into("<H", pe, 88, 0x20B)
            struct.pack_into("<H", pe, 156, 2 if binary == "zen2top-window" else 3)
            path = self.root / f"{binary}.exe"
            path.write_bytes(pe)
            return path

        def compile_setup(cmd):
            iss = Path(cmd[-1]).read_text(encoding="utf-8")
            payload = Path(next(arg.removeprefix("/DPayload=") for arg in cmd if arg.startswith("/DPayload=")))
            for name in installer.PAYLOAD.values():
                self.assertIn(name, iss)
                self.assertTrue((payload / name).is_file())
            self.assertIn("OutputBaseFilename=" + Path(installer.SETUP).stem, iss)
            self.assertIn("skipifsilent", iss)
            self.assertIn("PrivilegesRequired=lowest", iss)
            (payload / installer.SETUP).write_bytes(b"test setup")

        with patch.object(installer, "find_iscc", return_value=Path("ISCC.exe")), \
                patch.object(pgo, "find_lld_linker", return_value=(Path("rust-lld.exe"), False)), \
                patch.object(pgo, "build_release", side_effect=build), \
                patch.object(pgo, "run_cmd", side_effect=compile_setup), \
                patch.object(installer, "smoke_test") as smoke, \
                patch.dict(os.environ, {"GITHUB_SHA": "a" * 40}), \
                patch.object(installer.subprocess, "check_output", return_value="a" * 40):
            installer.package(self.out, None, True)
        smoke.assert_called_once()
        self.assertEqual(built, ["zen2top", "zen2top-window"])
        self.assertEqual({p.name for p in self.out.iterdir()}, {*installer.ASSETS, "SHA256SUMS"})
        checksums = (self.out / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(checksums), len(installer.ASSETS))
        publisher = (pgo.ROOT / ".github/workflows/release-publish.yml").read_text(encoding="utf-8")
        for name in installer.ASSETS:
            digest = hashlib.sha256((self.out / name).read_bytes()).hexdigest()
            self.assertIn(f"{digest}  {name}", checksums)
            self.assertIn(f'"{name}"', publisher)
        for binary in built:
            self.assertIn(f"profile-{binary}-sha256=", (self.out / "BUILD_INFO.txt").read_text())

    def test_tag_matches_workspace_and_smoke_refuses_personal_machine(self):
        version = installer.version_for(None)
        self.assertEqual(installer.version_for(f"v{version}"), version)
        with self.assertRaises(ValueError):
            installer.version_for("v999.999.999")
        with patch.dict(os.environ, {"RUNNER_ENVIRONMENT": "self-hosted"}), self.assertRaises(RuntimeError):
            installer.smoke_test(self.root)

    def test_release_workflow_avoids_powershell_tag_colon_scoping(self):
        workflow = (pgo.ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn('"+refs/tags/${tag}:refs/tags/${tag}"', workflow)
        self.assertIn('"refs/tags/${tag}^{commit}"', workflow)
        self.assertNotIn("$tag:", workflow)
        import shutil
        import subprocess
        if pwsh := shutil.which("pwsh"):
            out = subprocess.check_output(
                [pwsh, "-NoProfile", "-Command", '$tag = "v0.1.1"; "+refs/tags/${tag}:refs/tags/${tag}"'],
                text=True,
            ).strip()
            self.assertEqual(out, "+refs/tags/v0.1.1:refs/tags/v0.1.1")

    def test_pages_site_and_workflow_match_release_assets(self):
        html = (pgo.ROOT / "site/index.html").read_text(encoding="utf-8")
        js = (pgo.ROOT / "site/app.js").read_text(encoding="utf-8")
        pages_yml = (pgo.ROOT / ".github/workflows/pages.yml").read_text(encoding="utf-8")
        for name in (*installer.ASSETS, "SHA256SUMS"):
            self.assertIn(name, html)
            self.assertIn(f'"{name}"', js)
        self.assertIn("path: site", pages_yml)
        self.assertIn("actions/deploy-pages@v4", pages_yml)
