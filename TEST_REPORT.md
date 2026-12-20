# `TEST_REPORT.md` — `zen2top` Hardware-in-the-Loop Verification Report (G-24 / Issue #99)

## 1. Test Environment & Calibration

| Field | Measured Host Value |
| :--- | :--- |
| **Date (UTC)** | `2026-12-19` / `2026-12-20` (re-verified post-fix @ `e1f8745`) |
| **Commits Tested** | Initial baseline `dd84b08` (`#95`–`#98`); post-bugfix re-verification `e1f8745` (`BUG-1`..`BUG-4` fixed) |
| **CPU** | AMD Ryzen 5 3600X 6-Core Processor (6C / 12T, Zen 2 Matisse, Family `0x17`, 2 CCXs × 3C/6T) |
| **GPU** | AMD Radeon RX 5700 XT (Driver `32.0.21045.29003`) |
| **OS** | Microsoft Windows 11 Enterprise G (`10.0.26300`, Build `26300`) |
| **Toolchain** | `rustc 1.100.1` (`2026-11-25`), `cargo 1.100.1` |
| **AMD uProf** | `AMDuProfPcm.exe 6.0.1520.0 (Public)`, `AMDuProfCLI.exe 6.0.1520.0` |
| **Privileges** | Elevated Administrator (`BUILTIN\Administrators`); `SeLockMemoryPrivilege = false` on launched targets |
| **Config Isolation** | Isolated `--config target/test_reports/hil_config.toml` (zero writes to user profile, `AG-02`) |

### Phase 0: Pre-Flight Calibration & Preset Discovery

1. **Preset Discovery (`target/release/zen2top.exe --print-presets`):**
   - `kitchen-sink`: 15 packs, 35 Core PMC slots, 6-Mux (default `500 ms` interval; `0x430443` omitted for Zen 2 Family `0x17`)
   - `rtss`: 12 packs, 26 slots, 5-Mux
   - `balanced`: 6 packs, 12 slots, 2-Mux
   - `tlb-only`: 3 packs, 6 slots, 0-Mux
   - `mem-ccx-lab`: 3 packs, 5 slots, 0-Mux
   - `micro-arch`: 3 packs, 5 slots, 0-Mux
   - `pipeline`: 3 packs, 6 slots, 0-Mux
   - `backend-6q`: 1 pack, 6 slots, 0-Mux
2. **Host Latency Calibration (`target/release/zen2top.exe --calibrate --config target/test_reports/hil_config.toml --json-report target/test_reports/00_calibrate.json`):**
   - **Verdict:** `PASS` (`exit = 0`, `calibrated = true` persisted cleanly)
   - `measured_core_ghz`: **`3.964 GHz`**
   - `L1`: **`1.009 ns`** (`16 KiB`, min `1.000 ns`)
   - `L2`: **`3.273 ns`** (`256 KiB`, min `3.131 ns`)
   - `L3`: **`29.159 ns`** (`4 MiB`, min `24.631 ns`)
   - `DRAM (unloaded)`: **`79.996 ns`** (`128 MiB`, min `78.613 ns`)
   - `Branch mispredict penalty`: **`6.046 ns`** (`predictable 0.810 ns/br`, `unpredictable 3.833 ns/br`)
3. **Idle PMU Pre-Flight (`target/release/zen2top.exe --headless --config target/test_reports/hil_config.toml --duration 15 --preset kitchen-sink --json-report target/test_reports/00_preflight.json`):**
   - **Verdict:** **`BLOCKED`** (`exit = 3`, `evidence_gate_reason = "pmc_contention"`, `meta.calibrated = true`)
   - **Exact Occupying Holder (from `meta.pmc_contention` + read-only Win32 inspection):**
     - Host user process `"C:\mimalloc\zen2top.exe" --rtss --traffic-monitor` (PID `6372` on `2026-12-19`, PID `3776` on `2026-12-20`) driving `AMDuProfPcm.exe` (PID `18032` / `7228`).
     - `AMDProfilerLoadService.exe` (PID `2932`, protected / `evictable = false`).
   - Re-verified with `--preset balanced` (`exit = 3`) and `--preset tlb-only` (`exit = 3`). Per `TESTING.md` Rule 5 and `AG-08`, eviction safeguards were strictly respected and the user's running `zen2top` instance was **not** terminated.

---

## 2. Scorecard (Post-Fix Re-Verification @ `e1f8745`)

| Suite | Total | Passed | Failed | Blocked | Notes |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **Phase 1: Synthetic Micro-Benchmarks (`TESTING.md` §3.1–3.4)** | **26** | **7** | **0** | **19** | **100% (7/7) of executable zero-PMC/ETW/DXGI/gate scenarios PASS** after BUG-1..BUG-4 fixes; 19 PMU-dependent scenarios `BLOCKED` by active PMC holder (`exit = 3`) |
| **Phase 2: Real Self-Contained CLI Software (`TESTING.md` §4)** | **4** | **3** *(2 Win32-only + 1 full)* | **0** | **1** *(partial ETW + PMU stages)* | Allocator/VA-map fully verified live; compiler & compression verified in `--no-pmu`; live ETW Off-CPU stacks & 4-tier symbols verified (`measured_partial`, 0 leaked sessions; On-CPU `SampledProfile` `BLOCKED` by host `ERROR_BUSY`) |

### Executed Advisor Precision & False-Positive Rate (Phase 1 Executed Subset)

- **True Positives (`TP`):** `6` (`ctxsw-storm`, `ecoqos-throttled`, `noisy-neighbor`, `disk-io-stall`, `synth-dxgi-gpu --gpu-heavy`, `synth-dxgi-gpu --windowed-composed`)
- **False Positives (`FP` on `must_not_fire` checks):** `0` across `14` negative checks
- **False Negatives (`FN` on `must_fire` checks):** `0` (reduced from `2` to `0` after BUG-1 & BUG-4 fixes!)
- **Measured Advisor Precision (`TP / (TP + FP)`):** **`100.0%` (`6 / 6`)** on executed scenarios (`>= 95%` target met on executed subset; full-suite precision requires unblocking PMU scenarios)
- **Measured False-Positive Rate (`FP / total negative checks`):** **`0.0%` (`0 / 14`)** (`<= 5%` target met on executed subset; `0` false positives on `short-gate`)

---

## 3. Phase 1: Synthetic Results Table (`crates/synth_bench`)

All live captures used `target/release/zen2top.exe --headless --config target/test_reports/hil_config.toml` launching `target/release/synth_bench.exe` (built with `debug = "full"` for PDB support, non-focus-stealing `WS_EX_NOACTIVATE` DXGI window per `AG-02`, and Windows Job Object `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` helper cleanup).

### 3.1 CPU, Memory, TLB & Micro-Arch Scenarios (PMU-Dependent)

| Subcommand | Preset(s) | Observed Headline Metrics | Expected Advice (`must_fire` / `must_not_fire`) | Actual Advice / Status | Verdict |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `pointer-chase` | `kitchen-sink`, `mem-ccx-lab` | `exit=3` (`pmc_contention`) | `pmu.demand_dram_pointer_chase` / no Branch, iTLB, SMT, CCX, ILP | Blocked by `C:\mimalloc\zen2top.exe` (`AMDuProfPcm.exe`) | **BLOCKED** |
| `seq-stream` | `kitchen-sink` | `exit=3` (`pmc_contention`) | Control / no Demand DRAM, Branch, iTLB | Blocked by PMC occupant | **BLOCKED** |
| `bw-saturation` | `kitchen-sink`, `mem-ccx-lab` | `exit=3` (`pmc_contention`) | `pmu.dram_queueing_inflation` / no Demand DRAM, SMT, Branch | Blocked by PMC occupant | **BLOCKED** |
| `branch-mispredict` | `kitchen-sink`, `--packs Branches,ExactRetiring` | `exit=3` (`pmc_contention`) | `pmu.branch_mispredict_bound` / no DRAM, L3, dTLB, iTLB, I-Cache | Blocked by PMC occupant | **BLOCKED** |
| `cache-tier-l2` | `kitchen-sink` | `exit=3` (`pmc_contention`) | L2D dominant CPI tier / no Demand DRAM, dTLB, Branch | Blocked by PMC occupant | **BLOCKED** |
| `cache-tier-l3` | `kitchen-sink` | `exit=3` (`pmc_contention`) | L3 dominant CPI tier / no Demand DRAM, Branch, iTLB | Blocked by PMC occupant | **BLOCKED** |
| `misaligned-splits` | `micro-arch` | `exit=3` (`pmc_contention`) | `uarch.cache_line_splits` / no DRAM, Branch, Op-Cache | Blocked by PMC occupant | **BLOCKED** |
| `stlf-4k-alias` | `micro-arch` | `exit=3` (`pmc_contention`) | `uarch.stlf_interlocks` / no DRAM, Branch, Splits | Blocked by PMC occupant | **BLOCKED** |
| `false-sharing-ccx` | `mem-ccx-lab` | `exit=3` (`pmc_contention`) | Cross-CCX Bouncing (`0x430443`) + Spread / no Branch, iTLB, SMT | Blocked by PMC occupant *(also `0x430443` absent in Zen 2 Family `0x17` silicon)* | **BLOCKED** |
| `false-sharing-local` | `mem-ccx-lab` | `exit=3` (`pmc_contention`) | Control / no Cross-CCX Bouncing or Spread | Blocked by PMC occupant | **BLOCKED** |
| `dep-chain` | `kitchen-sink` | `exit=3` (`pmc_contention`) | `data_dependency_ilp_bound` / no DRAM, L3, L2, TLB, Branch, OC, Lock | Blocked by PMC occupant *(BUG-1 & BUG-2 both fixed in `e1f8745`)* | **BLOCKED** |
| `dtlb-thrash` | `tlb-only` (`--no-pmu` VA check run) | PMU `exit=3`; live `--no-pmu` VA map: **`ws=552.9 MiB`, `priv_4k=547.2 MiB`, `2m=0.0 MiB`** | `pmu.crt_heap_dtlb` / no iTLB, Branch, Op-Cache | PMU blocked (`exit=3`); VA-map invariant verified live | **BLOCKED** |
| `itlb-icache-jit` | `tlb-only`, `kitchen-sink` (`--no-pmu` VA check run) | PMU `exit=3`; live `--no-pmu` VA map: **`jit_4k=16.0 MiB`, `ws=22.0 MiB`** | iTLB + `win32.jit_4k_itlb_residual` + `pmu.icache_capacity_pressure` / no dTLB, Demand DRAM | PMU blocked (`exit=3`); JIT RWX 4 KiB VA-map invariant verified live | **BLOCKED** |
| `opcache-thrash` | `micro-arch` | `exit=3` (`pmc_contention`) | `uarch.opcache_thrashing` / no DRAM, dTLB, STLF | Blocked by PMC occupant | **BLOCKED** |
| `atomic-lock-storm` | `mem-ccx-lab` | `exit=3` (`pmc_contention`) | `uarch.serialized_lock_contention` / no Branch, iTLB | Blocked by PMC occupant | **BLOCKED** |
| `smt-contention` | `balanced` | `exit=3` (`pmc_contention`) | `pmu.smt_hot_contention` / no Cross-CCX, GPU-Bound | Blocked by PMC occupant | **BLOCKED** |
| `smt-saturated` | `balanced` | `exit=3` (`pmc_contention`) | Anti-Goal control / no `pmu.smt_hot_contention` | Blocked by PMC occupant | **BLOCKED** |
| `healthy-compute` | `kitchen-sink`, `balanced` | `exit=3` (`pmc_contention`) | `Verified Healthy` / no `HI` or `MD` anomaly | Blocked by PMC occupant | **BLOCKED** |
| `mux-hygiene` | `kitchen-sink` + `--baseline` | `exit=3` (`pmc_contention`) | `pmu.hygiene_mux_mismatch` (`mux_diff_warning == true`) | Blocked by PMC occupant | **BLOCKED** |

### 3.2 Zero-PMC Win32, Scheduler, Synthetic DXGI & Gate Scenarios (Executed Live — 7 / 7 PASS)

| Subcommand | Preset / Flags | Observed Headline Metrics | Expected Advice (`must_fire` / `must_not_fire`) | Actual Advice (Post-Fix @ `e1f8745`) | Verdict |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `ctxsw-storm` | `--no-pmu --duration 15 --warmup 2 --include-profiler` | `samples=30`, `ctx_sw=290,538/s` quiet (`85,990/s` w/ ETW), `sync_wait=81.7%` (`80.4%` w/ ETW), ETW Off-CPU: **`ntdll.dll!NtWaitForSingleObject` `41,936.6 ms` / `1,292,809` wakes** | `win32.ctx_sw_lock_storm` / no GPU-Bound, EcoQoS, Hard Page Faults | `win32.ctx_sw_lock_storm (Md)` fired; `gpu_bound`, `priority_ecoqos`, `hard_page_faults` `verified_healthy` (quiet run: `2.3 hard_pf/s`); live ETW Off-CPU + 4-tier symbols verified (`0` leaked ETW sessions) | **PASS** |
| `ecoqos-throttled` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, `priority=IDLE_PRIORITY_CLASS`, `ecoqos_active=true`, `c0=20.3%` | `win32.priority_ecoqos` / no Context-Switch Storm, Disk I/O | `verdict=win32_priority_ecoqos`; `win32.priority_ecoqos (Hi)` fired; `ctx_sw_lock_storm`, `disk_io_stall`, `gpu_bound`, `hard_page_faults` `verified_healthy` | **PASS** |
| `noisy-neighbor` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, `c0=37.7%`, **`noisy_neighbors=[["synth_bench.exe", 15152, 16.5%]]`** (`~198%` of 1 logical CPU), `0` orphaned helpers after exit | `win32.noisy_neighbor` / no EcoQoS, GPU-Bound | **BUG-1 FIXED:** `win32.noisy_neighbor (Hi)` fired naming exact 2-core helper PID `15152`; `priority_ecoqos`, `gpu_bound`, `disk_io_stall`, `ctx_sw_lock_storm` `verified_healthy` | **PASS** |
| `disk-io-stall` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, **`disk_read_mb_s=2790.5 MB/s`**, **`disk_read_iops=2661`**, `top_wait_reason=WrQueue` | `win32.disk_io_stall` / no GPU-Bound, EcoQoS | **BUG-4 FIXED:** `win32.disk_io_stall (Md)` fired (`2790.5 MB/s \| 2661 IOPS \| Top wait WrQueue`); `gpu_bound`, `priority_ecoqos`, `noisy_neighbor`, `ctx_sw_lock_storm` `verified_healthy` | **PASS** |
| `synth-dxgi-gpu --gpu-heavy` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, **`gpu_3d_pct=99.4%`**, `hot_c0=30.2%`, **`fps=35.1`**, `avg=28.46 ms`, `p99=30.06 ms`, spikes: **`[19061, 28.14ms, "HardPF 175/s, GPU 3D 100%"]`** | `win32.gpu_bound` + Present ETW active / no EcoQoS, Context-Switch Storm | **BUG-3a FIXED:** `verdict=gpu_bound`; `win32.gpu_bound (Hi)` + Present ETW + **QPC-aligned 1s spike correlations** active; `priority_ecoqos`, `ctx_sw_lock_storm`, `noisy_neighbor`, `disk_io_stall` `verified_healthy` | **PASS** |
| `synth-dxgi-gpu --windowed-composed` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, **`fps=1993.3`** quiet (`3370.7` post-fix), **`flip_mode="Composed: Flip"`**, `composed_flip_pct=100.0%` | `win32.composed_flip` / no Hard Page Faults, EcoQoS | `verdict=win32_composed_flip`; **only** `win32.composed_flip (Md)` fired on quiet host (`0` false positives; post-fix run also verified `Composed: Flip 100.0%` during background `.NET NGEN` `mscorsvw.exe` paging) | **PASS** |
| `short-gate` | `--no-pmu --duration 5 --interval 1 --warmup 1` (`pointer-chase`) | `samples=5` (`< 10`), `elapsed=5.01 s`, `evidence_gate_passed=false` | `evidence_gate_passed == false` / ANY finding (`*`) | `verdict=insufficient_data`, `findings=[]` (`0` false positives; PMU variant `BLOCKED`) | **PASS** |

---

## 4. Phase 2: Real Self-Contained CLI Software Critique & v0.4 Live Integration

1. **Compiler Workload (`cargo clean + build --release` on `crates/synth_bench`, `--no-pmu --duration 15 --warmup 1`):**
   - **Observed:** `exit=0`, `samples=30`, `elapsed=15.01 s`, `evidence_gate_passed=true`, `c0=15.7%`, `hard_page_faults_per_sec=1509.1/s` (cold compiler toolchain/rlib reads), `verdict=win32_hard_page_faults`, `verified_healthy=[gpu_bound, priority_ecoqos, ctx_sw_lock_storm, disk_io_stall]`.
   - **Critique:** Coherent with cold-cache compilation I/O; zero bogus GPU-Bound, EcoQoS, DPC/IRQ, or hardcoded-engine advice. Two-stage PMU confirmation (`kitchen-sink` -> 0-Mux) is **`BLOCKED`** by host PMC occupant.
2. **Compression CLI Workload (sustained 64 MiB `zlib` compress/decompress loop, `--no-pmu --duration 15 --warmup 1`):**
   - **Observed:** `exit=0`, `samples=30`, `elapsed=15.01 s`, `evidence_gate_passed=true`, `c0=14.1%`, `ws=13.9 MiB`, `verdict=win32_only_clear`, `findings=[]`, `verified_healthy=[gpu_bound, priority_ecoqos, ctx_sw_lock_storm, hard_page_faults, disk_io_stall]`.
   - **Critique:** Accurate — purely CPU/memory-resident compression with zero Win32 OS bottlenecks and zero false positives. PMU confirmation **`BLOCKED`**.
3. **Allocator Detection & VA-Map Real CLI (read-only inspection — `PASS`):**
   - **Layer 2 Empirical Signature Detection:** On `python.exe` (CPython 3.13), `zen2top` empirically reported `allocator_detected = "mimalloc (python313.dll)"`, `allocator_detection_method = "Embedded mimalloc v2 signature"` with zero DLL injection and zero hardcoded application tables.
   - **Generic Layer 1 Fallback:** On `synth_bench.exe`, `zen2top` reported `allocator_detected = "Unknown (Layer 1 OS Fallback)"`, `allocator_detection_method = "Mixed PE IAT HeapAlloc and VirtualAlloc; allocator unverified"`.
   - **VA-Map 2 MiB vs. 4 KiB Accuracy & Privilege Branching:** `dtlb-thrash` measured `private_rw_4k_mib = 547.2 MiB` / `private_rw_2m_mib = 0.0 MiB`; `itlb-icache-jit` measured `jit_4k_mib = 16.0 MiB` / `jit_2m_mib = 0.0 MiB` (matching exact `VirtualAlloc` sizes); `has_lock_memory_privilege = false` accurately flagged `--large locked out`.
4. **Live v0.4 Profiler Stage Checks (`#95`–`#98`):**
   - **G-20 Present ETW (`#95` — VERIFIED LIVE):** Live DXGI/DxgKrnl capture verified on RX 5700 XT (`35.1 FPS` GPU-heavy / `1993.3–3370.7 FPS` windowed-composed, `Composed: Flip`, exact p50/p95/p99/p99.9 percentiles, and QPC-aligned 1-second spike correlations `HardPF 175/s, GPU 3D 100%` after BUG-3a fix). Post-run `logman query -ets` confirmed **0 leaked `zen2top-*` sessions**.
   - **G-21 Live Zero-PMC ETW Profiler (`#96` — OFF-CPU VERIFIED LIVE, ON-CPU `BLOCKED`):** After BUG-3b fix (`e1f8745`), live `--no-pmu --include-profiler` on `synth_bench ctxsw-storm` returned `profiler_status = "measured_partial: On-CPU SampledProfile unavailable (ERROR_BUSY; ...) — Off-CPU CSwitch/ReadyThread stacks remain active"`, captured **`1,292,809` wakes (`41,936.6 ms` blocked)** attributed to **`ntdll.dll!NtWaitForSingleObject`** via live 4-tier symbols, and tore down cleanly with **0 leaked ETW sessions**. Host `SampledProfile` `ERROR_BUSY` (`0x800700aa`) was independently confirmed via Windows inbox `wpr -start CPU` while `AMDuProfPcm` holds the hardware profile counter.
   - **G-22 Four-Tier x64 Symbols (`#97` — VERIFIED LIVE):** Live PDB / PE Export / `.zen2sym.json` / `.pdata` resolution verified both in live ETW Off-CPU capture (`ntdll.dll!NtWaitForSingleObject`, `python313.dll!_PyEval_EvalFrameDefault`, `python313.dll!fn_0x63D30`) and via `cargo test --test symbols_tests` (9/9 PASS).
   - **G-23 Serialized AMDuProfCLI IBS Burst (`#98`):** `AMDuProfCLI.exe 6.0.1520.0` detected on host; live hardware burst **`BLOCKED`** by active PMC occupant (`C:\mimalloc\zen2top.exe`); coordinator pause/collect/report/cleanup/resume verified via `uprof_burst_tests` (12/12 PASS).

---

## 5. Defects Discovered During Initial HIL & Verified Fixed (`e1f8745`)

All 5 real-hardware defects surfaced during initial HIL execution (`dd84b08`) were fixed in commit `e1f8745` and verified:

1. **BUG-1 (`LiveWin32Sampler` missing `noisy_neighbors` — FIXED & VERIFIED LIVE):** Populated `win32_etw.noisy_neighbors` + `"noisy_neighbors"` from single-syscall `SystemProcessInformation` CPU deltas (`crates/zen2top-platform/src/live.rs`, `win32/threads.rs`). Re-run `clean_noisy_neighbor` fired `win32.noisy_neighbor (Hi)` on exact 2-core helper `synth_bench.exe (PID 15152): 16.5% system CPU (~198% of one logical CPU)`.
2. **BUG-2 (`ilp_exclusion` required silicon-absent `dc_cross_ccx_mpki` on Zen 2 — FIXED & UNIT-VERIFIED):** Updated `crates/zen2top-core/src/diagnostics/mod.rs` so `ilp_exclusion()` treats `dc_cross_ccx_mpki` as optional when omitted on Zen 2 Family `0x17` (still enforcing `< 0.5` when present). Verified via `diagnostics_core_tests`; live `dep-chain` remains `BLOCKED` by host PMC occupant.
3. **BUG-3a (`present_etw.rs` 1s Spike Correlator clock-domain mismatch — FIXED & VERIFIED LIVE):** Added `PROCESS_TRACE_MODE_RAW_TIMESTAMP` (`0x1000`) to `OpenTraceW` (`crates/zen2top-platform/src/win32/present_etw.rs`). Re-run `clean_dxgi_gpu_heavy` correlated live spikes cleanly (`[19061, 28.1383, "HardPF 175/s, GPU 3D 100%"]`).
4. **BUG-3b (`etw/profiler.rs` raw timestamps & Win11 System Logger — FIXED & VERIFIED LIVE):** Added `PROCESS_TRACE_MODE_RAW_TIMESTAMP`, switched to modern Win11 `EVENT_TRACE_SYSTEM_LOGGER_MODE` + separate `EnableTraceEx2`, split kernel+user `StackWalk` merging, and `measured_partial` reporting (`crates/zen2top-platform/src/etw/profiler.rs`). Verified live Off-CPU call stacks (`ntdll.dll!NtWaitForSingleObject`, `1.29M` wakes, `0` leaked ETW sessions).
5. **BUG-4 (`win32.disk_io_stall` gate vs. unbuffered `FILE_FLAG_NO_BUFFERING` — FIXED & VERIFIED LIVE):** Broadened `win32.disk_io_stall` (`crates/zen2top-core/src/diagnostics/win32_rules.rs`) to match both `WrPageIn` and unbuffered/queued I/O waits (`WrQueue`/`WrResource`/`Executive`/`UserRequest`) at `>= 50 MB/s` or `>= 1000 IOPS`. Re-run `clean_disk_io_stall` fired `win32.disk_io_stall (Md)` at `2790.5 MB/s | 2661 IOPS | Top wait WrQueue` with `0` false positives.

---

## 6. Strict Verdict Gate

**`STATUS: MORE TESTING NEEDED`**

### Exact Remaining Host Action to Reach `STATUS: NO FURTHER TESTING NEEDED`
All 5 real-hardware code defects uncovered during HIL have been fixed and verified (`7 / 7` executable Phase 1 scenarios PASS, `0` FAIL, `100.0%` executed precision, `0.0%` FPR). The **sole remaining blocker** is host PMC / kernel profile-source contention from the user's running `"C:\mimalloc\zen2top.exe" --rtss --traffic-monitor` (`AMDuProfPcm.exe`):
1. Stop `"C:\mimalloc\zen2top.exe" --rtss --traffic-monitor` (or clear PMCs via interactive `zen2top --unlock-pmc` with user confirmation) on a quiet host.
2. Execute the 19 blocked PMU scenarios in `TESTING.md` §3.1–3.4, the two-stage Phase 2 PMU checks (`kitchen-sink` -> 0-Mux), live On-CPU `SampledProfile` PDB attribution (`>50%`), and an on-demand `AMDuProfCLI` IBS burst, then re-score `TEST_REPORT.md`.
