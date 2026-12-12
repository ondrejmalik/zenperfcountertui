# Handoff Snapshot (`HANDOFF.md`)

> Updated only at milestone transitions (`handoff-sync`). Live queue is always the pinned GitHub `Roadmap` issue.

- **Active Milestone:** `v0.4-etw-profiler-hil` (`goal:v0.4-etw-profiler-hil`, `#95`–`#99`; #99 follows #95–#98).
- **Completed:**
  - `v0.1-foundation` (`G-01`..`G-06`: `zen2top-core` packs/bin-packer/CSV/CPI/baselines/Advisor, `zen2top-platform` traits/contention state machine/`--no-pmu` runner, `zen2top-cli` headless JSON v1).
  - `v0.2-platform-win32-pmu` (`G-07`..`G-13`: native Win32 RAII/topology/process/threads/memory/VA-map/IO/GPU/DPC/IFEO, live non-blocking multi-interval `AMDuProfPcm.exe` + PMC contention discovery/confirmed eviction, core-pinned TLB-clean `--calibrate`, read-only live allocator/Tier0 inspection, aligned live PMU+Win32 headless pipeline verified on Ryzen 5 3600X).
  - `v0.3-tui-live` (`G-14`..`G-19`: all six scoped issues closed; live seven-tab TUI, evidence-gated Advisor, confirmed native IFEO/affinity/PMC controls, raw-counter baselines, profiler shell). Stage review on `1871ef39fbcb0b280426223eb563c467f7e7d59d`: full local CI and no-PMU interactive smoke passed; real PMU HIL remains a v0.4 release gate.
- **Upcoming Pre-Seeded Milestones:** none.
- **Deferred Polish:** Non-blocking polish items tracked in pinned Backlog `#102`.
- **Verification:** `python scripts/ci.py all` (fmt, clippy, unit/doc tests, layers, hygiene, headless E2E, ratchet).
