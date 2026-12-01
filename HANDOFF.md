# Handoff Snapshot (`HANDOFF.md`)

> Updated only at milestone transitions (`handoff-sync`). Live queue is always the pinned GitHub `Roadmap` issue.

- **Active Milestone:** `v0.3-tui-live` (`goal:v0.3-tui-live`, `#89`–`#94`: `#89` unblocks parallel `#90`–`#94`).
- **Completed:**
  - `v0.1-foundation` (`G-01`..`G-06`: `zen2top-core` packs/bin-packer/CSV/CPI/baselines/Advisor, `zen2top-platform` traits/contention state machine/`--no-pmu` runner, `zen2top-cli` headless JSON v1).
  - `v0.2-platform-win32-pmu` (`G-07`..`G-13`: native Win32 RAII/topology/process/threads/memory/VA-map/IO/GPU/DPC/IFEO, live non-blocking multi-interval `AMDuProfPcm.exe` + PMC contention discovery/confirmed eviction, core-pinned TLB-clean `--calibrate`, read-only live allocator/Tier0 inspection, aligned live PMU+Win32 headless pipeline verified on Ryzen 5 3600X).
- **Upcoming Pre-Seeded Milestones:** `v0.4-etw-profiler-hil` (5 planned issues).
- **Deferred Polish:** Non-blocking polish items tracked in pinned Backlog `#102`.
- **Verification:** `python scripts/ci.py all` (fmt, clippy, unit/doc tests, layers, hygiene, headless E2E, ratchet).
