# Project Goals, Non-Goals & Anti-Goals (`GOALS.md`)

> Every PR must advance an active Goal (`G-*`) and never violate an Anti-Goal (`AG-*`). Changes to `GOALS.md` pause for human merge (`needs-human`). Full technical spec: [docs/ARCHITECTURE_RULES.md](docs/ARCHITECTURE_RULES.md).

## Active Milestone: `v0.2-platform-win32-pmu`

- **Exit Criteria:** All `G-07`..`G-13` merged, `python scripts/ci.py all` green, and `--headless` / `--calibrate` / `--no-pmu` live Win32 + AMDuProfPcm pipeline working end-to-end.
- **Active Label:** `goal:v0.2-platform-win32-pmu`

### Active Goals (`G-07`..`G-13`)
- **`G-07` — Win32 RAII Core, Topology & Process Attach (`platform`):** `SafeHandle`, CCX/SMT CPU topology, process enumeration/attach (`win32/{handle,topology,process}.rs`).
- **`G-08` — Win32 Threads, Affinity, Memory, VA Map & Disk I/O (`platform`):** Per-thread CPU/priority/EcoQoS/affinity, working-set/PDH hard faults, 2 MiB VA map, Disk I/O, `SeLockMemoryPrivilege`.
- **`G-09` — Win32 GPU 3D, DPC/IRQ & IFEO Modules (`platform`):** Vendor-agnostic `D3DKMT` GPU 3D utilization, per-CPU DPC/IRQ, loaded modules + HKLM `LargePageDLLs` IFEO reader/writer.
- **`G-10` — Live `AMDuProfPcm.exe` Worker & PMC Contention (`platform`):** Real AMDuProfPcm runner, ETW/handle PMC occupant discovery, critical-OS blocklist, confirmed eviction.
- **`G-11` — Host Latency Calibrator (`platform`):** `--calibrate` L1/L2/L3/DRAM pointer-chase + random branch mispredict microbenchmark.
- **`G-12` — Live Allocator Inspection (`platform`):** `tier0.dll` mimalloc v2 reader + generic / `rminject` allocator detection.
- **`G-13` — Live Pipeline Wiring (`platform`, `product`):** Wire live Win32 telemetry, AMDuProfPcm, `--calibrate`, and `--unlock-pmc` into `zen2top-cli`.

## Completed & Pre-Seeded Milestones
- **Completed:** `v0.1-foundation` (`G-01`..`G-06`: Zen 2 PMU packs, bin-packer, CSV/CPI stack, A/B baselines, pure Advisor engine, platform traits, headless CLI JSON v1).
- **Pre-Seeded (`planned`):** `v0.3-tui-live` (7-tab borderless `ratatui` TUI, Braille plots, modals, CCX strip).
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
