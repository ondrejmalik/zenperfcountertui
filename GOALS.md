# Project Goals, Non-Goals & Anti-Goals (`GOALS.md`)

> Every PR must advance an active Goal (`G-*`) and never violate an Anti-Goal (`AG-*`). Changes to `GOALS.md` pause for human merge (`needs-human`). Full technical spec: [docs/ARCHITECTURE_RULES.md](docs/ARCHITECTURE_RULES.md).

## Active Milestone: `v0.3-tui-live`

- **Exit Criteria:** All `G-14`..`G-19` merged, `python scripts/ci.py all` green, and the 7-tab borderless `ratatui` TUI (KPIs, 2-line CPI stack, Braille plots, IFEO manager, Advisor quick-jump, Threads/Affinity sandbox, interactive modals) working live with zero `AG-06` clutter violations.
- **Active Label:** `goal:v0.3-tui-live`

### Active Goals (`G-14`..`G-19`)
- **`G-14` — TUI Shell, Terminal RAII Guard & Non-Blocking Loop (`product`):** Add `ratatui`/`crossterm`, wire `zen2top-cli/src/main.rs`, panic-safe terminal restore, <=2 top / 1 bottom chrome lines (`AG-06`), 7-tab navigation, and live snapshot channel (`#89`).
- **`G-15` — Tab 1 Overview (`product`):** KPIs (`IPC`, `Ret %`, `Inst/s`, `Cyc/s`, `Eff GHz`), 2-line Exclusive CPI Stack, Braille plots, and toggleable CCX/SMT strip (`c`, default OFF) (`#90`).
- **`G-16` — Tab 2 Cache & Memory + Tab 3 TLB & IFEO Manager (`product`):** Active-pack-only cache metrics (zero `--` padding walls) and confirmed HKLM `LargePageDLLs`/`UseLargePages` toggle (`#91`).
- **`G-17` — Tab 4 Memory/Allocator + Tab 5 Evidence-Gated Advisor (`product`):** Layer 1 VA map, read-only Layer 2 allocator/Tier0 heatmap, human-readable Advisor verdict + `Proof:` + Verified Healthy strip + `Enter` quick-jump (`#92`).
- **`G-18` — Tab 6 Threads/Frames/Affinity Sandbox + Tab 7 Profiler Shell (`platform`, `product`):** Per-thread table (`start_address`/`GetThreadDescription`), SMT `⇄` flagging, live affinity presets + `R` revert, and Tab 7 shell ready for `v0.4` (`#93`).
- **`G-19` — Interactive Modals (`product`):** Process picker (`p`), PMU pack/preset picker (`m`), A/B baselines (`b`), Default-No PMC contention warning modal, and `?` help/glossary (`#94`).

## Completed & Pre-Seeded Milestones
- **Completed:** `v0.1-foundation` (`G-01`..`G-06`: Zen 2 PMU packs, bin-packer, CSV/CPI stack, A/B baselines, pure Advisor engine, platform traits, headless CLI JSON v1).
- **Completed:** `v0.2-platform-win32-pmu` (`G-07`..`G-13`: Win32 RAII/topology/process/threads/memory/VA-map/IO/GPU/DPC/IFEO, live `AMDuProfPcm.exe` + PMC contention discovery/eviction, `--calibrate`, live read-only allocator inspection, live headless pipeline).
- **Pre-Seeded (`planned`):** `v0.4-etw-profiler-hil` (DXGI Present ETW, On/Off-CPU ETW profiler, 4-tier x64 `SymbolResolver`, on-demand IBS burst, HIL verification).

## Non-Goals (`NG-*`)
- `NG-01` AMD Top-Down Pipeline Mode (Zen 4+ only; never fabricate on Zen 2).
- `NG-02` Continuous 1 Hz live IBS streaming (IBS is strictly on-demand batch on Tab 7).
- `NG-03` Linux/macOS ports (Windows 11 native only).
- `NG-04` Vendor GPU SDKs (NVAPI/ADL/IGCL; use `D3DKMT` only).
- `NG-05` Telemetry servers, cloud sync, or web UIs.

## Anti-Goals (`AG-*` — Hard Reject)
- `AG-01` Silent fallbacks masking errors or faking passing gates.
- `AG-02` Global OS input injection (`SendInput`, focus theft) or writing to real user profiles in tests.
- `AG-03` Layer violations (`zen2top-cli` -> `zen2top-platform` -> `zen2top-core` strictly).
- `AG-04` Unjustified `B A A B` hot-path regressions without `perf-override-approved`.
- `AG-05` Scope creep outside the issue's Touch Scope.
- `AG-06` UI clutter violating `docs/ARCHITECTURE_RULES.md` §5.1.
- `AG-07` Math/hardware dishonesty (hardcoded app tables, normalized 100% CPI, `<0.25` CPI floor, orphan verdicts).
- `AG-08` Unsafe runtime pollution (PowerShell spawn, `SuspendThread`, NT heap lock walks, concurrent `AMDuProfPcm`+`AMDuProfCLI`, silent PMC eviction, killing OS processes).
- `AG-09` Leaked Win32 `HANDLE`s/ETW sessions, `unsafe` outside `zen2top-platform`, or `unsafe` without `// SAFETY:`.
- `AG-10` Panicking on `ERROR_ACCESS_DENIED`, missing AMDuProf/PDBs, or pre-22H2 APIs (always degrade gracefully).
