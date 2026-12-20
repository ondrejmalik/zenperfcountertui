# `TEST_REPORT.md` — `zen2top` Hardware-in-the-Loop Verification Report (G-24 / Issue #99)

## 1. Test Environment & Calibration

| Field | Measured Host Value |
| :--- | :--- |
| **Date (UTC)** | `2026-12-19` / `2026-12-20` |
| **Commit Tested** | `dd84b08` (`profiler_stage_whole`, `#95`–`#98` integrated) |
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

## 2. Scorecard

| Suite | Total | Passed | Failed | Blocked | Notes |
| :--- | :---: | :---: | :---: | :---: | :--- |
| **Phase 1: Synthetic Micro-Benchmarks (`TESTING.md` §3.1–3.4)** | **26** | **5** | **2** | **19** | All 7 zero-PMC/gate scenarios executed live; 19 PMU-dependent scenarios `BLOCKED` by active PMC holder (`exit = 3`) |
| **Phase 2: Real Self-Contained CLI Software (`TESTING.md` §4)** | **4** | **3** *(2 Win32-only + 1 full)* | **0** | **1** *(+ PMU stages)* | Allocator/VA-map fully verified live; compiler & compression verified in `--no-pmu`; ETW profiler `BLOCKED` (`ERROR_BUSY` graceful degradation verified) |

### Executed Advisor Precision & False-Positive Rate (Phase 1 Executed Subset)

- **True Positives (`TP`):** `4` (`ctxsw-storm`, `ecoqos-throttled`, `synth-dxgi-gpu --gpu-heavy`, `synth-dxgi-gpu --windowed-composed`)
- **False Positives (`FP` on `must_not_fire` checks):** `0` across `14` negative checks
- **False Negatives (`FN` on `must_fire` checks):** `2` (`noisy-neighbor` [BUG-1], `disk-io-stall` [BUG-4])
- **Measured Advisor Precision (`TP / (TP + FP)`):** **`100.0%` (`4 / 4`)** on executed scenarios (`>= 95%` target met on executed subset; full-suite precision requires unblocking PMU scenarios)
- **Measured False-Positive Rate (`FP / total negative checks`):** **`0.0%` (`0 / 14`)** (`<= 5%` target met on executed subset; `0` false positives on `short-gate`)

---

## 3. Phase 1: Synthetic Results Table (`crates/synth_bench`)

All live captures used `target/release/zen2top.exe --headless --config target/test_reports/hil_config.toml` launching `target/release/synth_bench.exe` (built with `debug = "full"` for PDB support, non-focus-stealing `WS_EX_NOACTIVATE` DXGI window per `AG-02`).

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
| `dep-chain` | `kitchen-sink` | `exit=3` (`pmc_contention`) | `data_dependency_ilp_bound` / no DRAM, L3, L2, TLB, Branch, OC, Lock | Blocked by PMC occupant *(also see BUG-1 & BUG-2 below)* | **BLOCKED** |
| `dtlb-thrash` | `tlb-only` (`--no-pmu` VA check run) | PMU `exit=3`; live `--no-pmu` VA map: **`ws=552.9 MiB`, `priv_4k=547.2 MiB`, `2m=0.0 MiB`** | `pmu.crt_heap_dtlb` / no iTLB, Branch, Op-Cache | PMU blocked (`exit=3`); VA-map invariant verified live | **BLOCKED** |
| `itlb-icache-jit` | `tlb-only`, `kitchen-sink` (`--no-pmu` VA check run) | PMU `exit=3`; live `--no-pmu` VA map: **`jit_4k=16.0 MiB`, `ws=22.0 MiB`** | iTLB + `win32.jit_4k_itlb_residual` + `pmu.icache_capacity_pressure` / no dTLB, Demand DRAM | PMU blocked (`exit=3`); JIT RWX 4 KiB VA-map invariant verified live | **BLOCKED** |
| `opcache-thrash` | `micro-arch` | `exit=3` (`pmc_contention`) | `uarch.opcache_thrashing` / no DRAM, dTLB, STLF | Blocked by PMC occupant | **BLOCKED** |
| `atomic-lock-storm` | `mem-ccx-lab` | `exit=3` (`pmc_contention`) | `uarch.serialized_lock_contention` / no Branch, iTLB | Blocked by PMC occupant | **BLOCKED** |
| `smt-contention` | `balanced` | `exit=3` (`pmc_contention`) | `pmu.smt_hot_contention` / no Cross-CCX, GPU-Bound | Blocked by PMC occupant | **BLOCKED** |
| `smt-saturated` | `balanced` | `exit=3` (`pmc_contention`) | Anti-Goal control / no `pmu.smt_hot_contention` | Blocked by PMC occupant | **BLOCKED** |
| `healthy-compute` | `kitchen-sink`, `balanced` | `exit=3` (`pmc_contention`) | `Verified Healthy` / no `HI` or `MD` anomaly | Blocked by PMC occupant | **BLOCKED** |
| `mux-hygiene` | `kitchen-sink` + `--baseline` | `exit=3` (`pmc_contention`) | `pmu.hygiene_mux_mismatch` (`mux_diff_warning == true`) | Blocked by PMC occupant | **BLOCKED** |

### 3.2 Zero-PMC Win32, Scheduler, Synthetic DXGI & Gate Scenarios (Executed Live)

| Subcommand | Preset / Flags | Observed Headline Metrics | Expected Advice (`must_fire` / `must_not_fire`) | Actual Advice | Verdict |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `ctxsw-storm` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, `ctx_sw=290,538/s` (`388,740/s` quiet run), `sync_wait=81.7%` (`82.9%` quiet), `wait=WrQueue` | `win32.ctx_sw_lock_storm` / no GPU-Bound, EcoQoS, Hard Page Faults | `verdict=win32_ctx_sw_lock_storm`; `win32.ctx_sw_lock_storm (Md)` fired; `gpu_bound`, `priority_ecoqos`, `hard_page_faults` all `verified_healthy` | **PASS** |
| `ecoqos-throttled` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, `priority=IDLE_PRIORITY_CLASS`, `ecoqos_active=true`, `c0=52.5%` | `win32.priority_ecoqos` / no Context-Switch Storm, Disk I/O | `verdict=win32_priority_ecoqos`; `win32.priority_ecoqos (Hi)` fired; 0 false positives (`5` verified healthy) | **PASS** |
| `noisy-neighbor` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, `c0=66.5%` (2-core helper burner active), **`noisy_neighbors=[]`** (`noisy_neighbors` absent from `available_metrics`) | `win32.noisy_neighbor` / no EcoQoS, GPU-Bound | `win32.noisy_neighbor` **did NOT fire** (**BUG-1**); `priority_ecoqos`, `gpu_bound` clear | **FAIL** |
| `disk-io-stall` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, **`disk_read_mb_s=2546.1 MB/s`**, `top_wait_reason=WrQueue` | `win32.disk_io_stall` / no GPU-Bound, EcoQoS | `win32.disk_io_stall` **did NOT fire** (**BUG-4**: rule requires `top_wait_reason == "WrPageIn"`); `gpu_bound`, `priority_ecoqos` clear | **FAIL** |
| `synth-dxgi-gpu --gpu-heavy` | `--no-pmu --duration 15 --warmup 2 --affinity 0x800` | `samples=30`, **`gpu_3d_pct=99.4%`**, `hot_c0=18.1%`, **`fps=30.1`**, `avg=33.20 ms`, `p99=53.88 ms`, `flip='Composed: Flip'` | `win32.gpu_bound` + Present ETW active / no EcoQoS, Context-Switch Storm | `verdict=gpu_bound`; `win32.gpu_bound (Hi)` + Present ETW active; `priority_ecoqos`, `ctx_sw_lock_storm` `verified_healthy` *(note BUG-3 in spike correlator)* | **PASS** |
| `synth-dxgi-gpu --windowed-composed` | `--no-pmu --duration 15 --warmup 2` | `samples=30`, **`fps=1993.3`**, `avg=0.50 ms`, **`flip_mode='Composed: Flip'`**, `composed_flip_pct=100.0%` | `win32.composed_flip` / no Hard Page Faults, EcoQoS | `verdict=win32_composed_flip`; **only** `win32.composed_flip (Md)` fired; 0 false positives | **PASS** |
| `short-gate` | `--no-pmu --duration 5 --interval 1 --warmup 1` (`pointer-chase`) | `samples=5` (`< 10`), `elapsed=5.0 s`, `evidence_gate_passed=false` | `evidence_gate_passed == false` / ANY finding (`*`) | `verdict=insufficient_data`, `findings=[]` (`0` false positives; PMU variant `BLOCKED`) | **PASS** |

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
   - **G-20 Present ETW (`#95`):** Live DXGI/DxgKrnl capture verified on RX 5700 XT (`30.1 FPS` GPU-heavy / `1993.3 FPS` windowed-composed, `Composed: Flip`, exact p50/p95/p99/p99.9 percentiles). Post-run `logman query -ets` confirmed **0 leaked `zen2top-*` sessions** (`RAII` teardown verified). **BUG-3** discovered in 1-second spike correlator clock-domain alignment.
   - **G-21 Live Zero-PMC ETW Profiler (`#96`):** `--include-profiler` on `synth_bench pointer-chase` and `branch-mispredict` exited `0` and degraded honestly with `profiler_status = "degraded: ETW kernel profiler resource busy (ERROR_BUSY; another profiler or system logger may hold the profile source)"`, omitting `profiler` JSON without panic and leaking `0` ETW sessions (`>50%` live PDB attribution **`BLOCKED`** while host holds kernel profile source).
   - **G-22 Four-Tier x64 Symbols (`#97`):** Live PDB / PE Export / `.zen2sym.json` / `.pdata` resolution verified on this host via `cargo test --test symbols_tests` (9/9 PASS).
   - **G-23 Serialized AMDuProfCLI IBS Burst (`#98`):** `AMDuProfCLI.exe 6.0.1520.0` detected on host; live hardware burst **`BLOCKED`** by active PMC occupant (`C:\mimalloc\zen2top.exe`); coordinator pause/collect/report/cleanup/resume verified via `uprof_burst_tests` (12/12 PASS).

---

## 5. Genuine `zen2top` Defects Uncovered by HIL Testing

These real defects were identified empirically on Zen 2 / Windows 11 hardware (not worked around or masked, per `AG-01` & `TESTING.md` Rule 4):

1. **BUG-1 (`LiveWin32Sampler` omits `noisy_neighbors`):** `crates/zen2top-platform/src/live.rs` never populates `Win32EtwSummary::noisy_neighbors` or pushes `"noisy_neighbors"` into `available_metrics`. As a result, `win32.noisy_neighbor` can never fire in live runs (`noisy-neighbor` **FAIL**), and `ilp_exclusion()` (`crates/zen2top-core/src/diagnostics/mod.rs:1461`, which requires `"noisy_neighbors"` + `"win32.noisy_neighbor"` healthy check) is also blocked from firing live.
2. **BUG-2 (`ilp_exclusion` requires silicon-absent `dc_cross_ccx_mpki` on Zen 2):** `crates/zen2top-core/src/diagnostics/mod.rs:1443` puts `"dc_cross_ccx_mpki"` in `ilp_exclusion`'s `required_metrics`, even though `crates/zen2top-core/src/packs.rs:236-245` omits `0x430443` on AMD Family `0x17` (Zen 2). Compare `high_ipc_execution_regime()` (line 1286), which correctly treats `dc_cross_ccx_mpki` as optional.
3. **BUG-3 (`present_etw.rs` 1-second Spike Correlator clock-domain mismatch):** `crates/zen2top-platform/src/win32/present_etw.rs:1108` opens the ETW consumer with `PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD` without `PROCESS_TRACE_MODE_RAW_TIMESTAMP` (`0x0000_1000`). Windows converts `EVENT_HEADER.TimeStamp` to 100 ns `FILETIME` (`~1.344e13` ms), while `LiveWin32Sampler` stamps `SpikeTelemetrySample` with boot-relative `qpc_now_ms()` (`~1e7` ms). Consequently, all 13 live spikes in `dxgi-gpu-heavy-pinned` reported `"DXGI Present: no aligned telemetry in 1s window"` despite aligned 500 ms telemetry buckets.
4. **BUG-4 (`win32.disk_io_stall` gate vs. `TESTING.md` unbuffered I/O):** `crates/zen2top-core/src/diagnostics/win32_rules.rs:483` gates `win32.disk_io_stall` on `top_wait_reason == "WrPageIn"`. Synchronous unbuffered `ReadFile` (`FILE_FLAG_NO_BUFFERING`, `2546.1 MB/s` measured) produces `WrQueue` / `Executive` wait reasons rather than `WrPageIn` (which is specific to memory-mapped page faults).

---

## 6. Strict Verdict Gate

**`STATUS: MORE TESTING NEEDED`**

### Exact Next Code Changes & Tests Required to Reach `STATUS: NO FURTHER TESTING NEEDED`
1. **Fix BUG-1** in `crates/zen2top-platform/src/live.rs`: sample per-process CPU% via `SystemProcessInformation`, populate `win32.noisy_neighbors`, and emit `"noisy_neighbors"` in `available_metrics`.
2. **Fix BUG-2** in `crates/zen2top-core/src/diagnostics/mod.rs`: make `dc_cross_ccx_mpki` optional in `ilp_exclusion()` (matching `high_ipc_execution_regime()` for Zen 2 Family `0x17`).
3. **Fix BUG-3** in `crates/zen2top-platform/src/win32/present_etw.rs` (and verify `crates/zen2top-platform/src/etw/profiler.rs`): pass `PROCESS_TRACE_MODE_RAW_TIMESTAMP` (`0x0000_1000`) when consuming `client_context = 1` QPC sessions so spike timestamps align with `qpc_now_ms()`.
4. **Align BUG-4** (`win32.disk_io_stall` rule vs. `TESTING.md` `disk-io-stall`): decide whether `win32.disk_io_stall` should fire on sustained high `disk_read_mb_s`/`disk_write_mb_s` without requiring `WrPageIn`, or add a memory-mapped page-in wait mode if `WrPageIn` is intentionally required.
5. **Clear Host PMC Occupant & Re-run Full Suite:** Stop `"C:\mimalloc\zen2top.exe" --rtss --traffic-monitor` (or run interactive `zen2top --unlock-pmc` with user confirmation) on a quiet host, then execute all 19 blocked PMU scenarios, the two-stage Phase 2 PMU checks, live `--include-profiler` PDB attribution, and an on-demand `AMDuProfCLI` IBS burst.
