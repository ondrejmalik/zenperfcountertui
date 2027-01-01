# Windows builds and GitHub Releases

## Keep the two dashboards together

Start with `crates/zen2top-cli/src/ui/`. Keep sampling and commands in `mod.rs` and `app.rs`. Share metric derivation and dialog state across renderers. Update the TUI tab or modal and its GPUI counterpart in `desktop/` in the same change. The TUI owns the eight-tab order, navigation and safety rules. Use pixel charts, hover values and visible-row layout in GPUI. Keep GPUI optional on the default CLI path.

For each user-visible change, check the normal, missing-data and held-sample states. Exercise target changes, selection and keyboard shortcuts in both interfaces. Verify confirmation cancellation and that hidden or clipped content cannot authorize an action. Update help, tests and training when behavior changes. Record intentional presentation differences in the PR.

## Validate on Windows

Use Windows 11 x64, stable Rust MSVC with `llvm-tools`, Visual Studio C++ Build Tools, a Windows SDK including `rc.exe` and `fxc.exe`, Python 3.11+ and Inno Setup 6.3 or later. Use an x86-64-v3 capable host for training. Run from a clean checkout.

```powershell
rustup component add llvm-tools
python scripts/ci.py all
python scripts/build_pgo_installer.py
```

The `all` gate includes the default CLI tests and the `window` stage. Use `python scripts/ci.py window` for focused GPUI checks. It runs replay tests on other hosts and adds Clippy, native linking and a Windows GUI subsystem check on Windows. The installer contract tests run in `hygiene`. Hardware validation still follows [TESTING.md](../TESTING.md).

## Profile-guided optimization

`scripts/build_pgo_installer.py` invokes `scripts/build_pgo_release.py` independently for each binary. Each pass builds the locked release for `x86_64-pc-windows-msvc` with `target-cpu=x86-64-v3`, fat LTO and LLD. Only the instrumented build enables `zen2top_pgo_training`. Each workload must write fresh nonempty raw profiles. Rust's LLVM tools merge them per binary. The final pass uses that binary's merged profile and ext-TSP block placement, with the training entry point compiled out.

- **Terminal and headless** train the TUI, overlay mapping, system-wide Win32 and attached no-PMU captures. The headless reports must contain at least two samples.
- **Window** trains the separate GUI executable with the `window` feature, shared synthetic PMU stream, all eight native tab layouts, detail navigation, chart geometry and hover lookups. The replay runs before platform initialization. It excludes GPU presentation, font shaping and live hardware. Test those on a Windows desktop.
- Keep the scenarios in `ui/pgo_training.rs`, `ui/desktop/mod.rs` and the Python workload list aligned. Use scratch configuration, with no PMU acquisition, overlay publication or user input injection during training.

For individual builds with retained profiles, use separate output paths.

```powershell
python scripts/build_pgo_release.py --binary zen2top --profile-output target/cli.profdata
python scripts/build_pgo_release.py --binary zen2top-window --profile-output target/window.profdata
```

Use `--no-pgo` only for comparison runs. Keep `--native`, local Rust flags, raw profiles, merged profiles and debug builds out of published bundles. A training failure blocks packaging. Fix the workload or toolchain and repeat the entire affected pass.

## Installer and preview

`installer/zen2top.iss` has a stable application ID for in-place upgrades. Keep the per-user scope, optional shortcuts, opt-in sign-in behavior and silent-install guard. Never bundle AMD drivers. The installer does not change PATH. Check the installer and both portable files together on Windows.

The **installer preview** workflow runs manually or on pushes to `build/installer/**`. It has read-only repository permissions and uploads a seven-day Actions artifact. It uses the same packaging action as release. On a disposable GitHub-hosted Windows runner the action silently installs in a temporary directory, verifies both installed hashes, runs the installed CLI's preset listing and uninstalls. Keep `--smoke` off developer machines because setup registers an uninstaller.

## Publish from reviewed main

1. Complete review and the hardware and CI gates. Resolve any open `release-blocker` issues. Set the workspace version in `Cargo.toml`, refresh `Cargo.lock` and merge the version change. Protected paths require human merge.
2. With explicit release authorization, use a unique existing tag `vX.Y.Z` pointing to the exact current `main` commit for workspace version `X.Y.Z`. Never move a released tag. Pushing a tag alone does not publish.
3. The repository owner runs **release** on `main` with the tag and `dry_run=true`. Inspect the build and **trusted release publisher** runs. Verify the installer, TUI and window on Windows, including an upgrade and uninstall. Confirm the SHA-256 manifest and the two profile digests in `BUILD_INFO.txt`.
4. With publication approval, repeat on the same commit with `dry_run=false`. The read-only build uploads `release-bundle`. The separate privileged publisher validates repository, actor, workflow, tag, commit, asset allowlist, build metadata and checksums. Treat downloaded artifacts as data. Never execute them in the publisher. Existing assets can be replaced by a repeat publication, so confirm that intent first.
5. Check the [release page](https://github.com/ondrejmalik/zenperfcountertui/releases). Expect `zen2top-setup-x64-v3.exe`, `zen2top-windows-x64.exe`, `zen2top-window.exe`, `BUILD_INFO.txt` and `SHA256SUMS`. Keep `release-metadata.json` internal. Update the builder, installer, publisher allowlist and tests together if names change.
