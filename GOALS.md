# Project Goals, Non-Goals & Anti-Goals (`GOALS.md`)

> Every PR must advance an active Goal (`G-*`) and never violate an Anti-Goal (`AG-*`). Changes to `GOALS.md` pause for human merge (`needs-human`). Full technical spec: [docs/ARCHITECTURE_RULES.md](docs/ARCHITECTURE_RULES.md).

## Active Milestone: `v0.4-etw-profiler-hil`

- **Exit Criteria:** All `G-20`..`G-24` merged, `python scripts/ci.py all` green, real ETW Present and zero-PMC profiling with bounded, PID-filtered call trees, live four-tier symbols, serialized on-demand IBS capture with guaranteed recovery, and `TEST_REPORT.md` documenting >=95% Advisor precision on Zen 2 hardware without weakening `TESTING.md` assertions.
- **Active Label:** `goal:v0.4-etw-profiler-hil`

### Active Goals (`G-20`..`G-24`)
- **`G-20` — Present ETW (`platform`, `product`):** Complete the existing DXGI/DxgKrnl monitor, frametime percentiles, flip mode and 1-second spike correlation; RAII teardown and graceful degradation (`#95`).
- **`G-21` — Live Zero-PMC ETW Profiler (`platform`, `product`):** Native SampledProfile/CSwitch/StackWalk On/Off-CPU call trees, bounded target-PID attribution, clean session teardown and live/headless integration (`#96`).
- **`G-22` — Four-Tier x64 Symbols (`platform`):** Populate the existing resolver from live PDB, PE exports, `.zen2sym.json` and PE `.pdata`, in that order; degrade gracefully (`#97`).
- **`G-23` — On-Demand IBS Burst (`platform`, `product`):** 5–10s AMDuProfCLI capture serialized through PmuCoordinator; integrate Tab 8 with reliable cleanup and PCM restart even on errors (`#98`).
- **`G-24` — Hardware-in-the-Loop Advisor Verification (`platform`, `product`):** Execute TESTING.md on Zen 2, using current supported presets without weakening assertions; publish real measurements, >=95% precision and explicit blocked cases (`#99`, after #95–#98).

## Native window milestone

- **`G-25` — Windows GPUI Fast dashboard (`product`, `platform`)**. Provide a separate console-free executable with the eight current TUI regions, controls, dialogs and shared telemetry. Train both binaries with PGO and ship them together via the per-user installer and verified GitHub release. Verify native Windows rendering, selection, sample gaps and minimized overhead before release. This milestone leaves the v0.4 hardware gate in place.

## Completed & Pre-Seeded Milestones
- **Completed:** `v0.1-foundation` (`G-01`..`G-06`: Zen 2 PMU packs, bin-packer, CSV/CPI stack, A/B baselines, pure Advisor engine, platform traits, headless CLI JSON v1).
- **Completed:** `v0.2-platform-win32-pmu` (`G-07`..`G-13`: Win32 RAII/topology/process/threads/memory/VA-map/IO/GPU/DPC/IFEO, live `AMDuProfPcm.exe` + PMC contention discovery/eviction, `--calibrate`, live read-only allocator inspection, live headless pipeline).
- **Completed:** `v0.3-tui-live` (`G-14`..`G-19`: seven-tab TUI, terminal RAII, live snapshots, modeled CPI and Braille plots, cache/TLB and confirmed IFEO, read-only memory/allocator inspection, evidence-gated Advisor, thread affinity sandbox, profiler shell and modals).

## Non-Goals (`NG-*`)
- `NG-01` AMD Top-Down Pipeline Mode (Zen 4+ only; never fabricate on Zen 2).
- `NG-02` Continuous 1 Hz live IBS streaming (IBS is strictly on-demand batch on Tab 8).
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
