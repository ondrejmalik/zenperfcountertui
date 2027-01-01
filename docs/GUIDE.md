<img src="prototype/assets/icon.svg" width="64" height="64" alt="zen2top icon">

# zen2top (ZENperfCounterTUI)

[![CI](https://github.com/ondrejmalik/zenperfcountertui/actions/workflows/ci.yml/badge.svg)](https://github.com/ondrejmalik/zenperfcountertui/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](#license)
[![Platform](https://img.shields.io/badge/platform-Windows%2011%20x64-blue.svg)](#requirements)

A native Rust **hardware performance monitor and bottleneck advisor for AMD Zen 2 on Windows 11**, with a terminal dashboard, a native GPUI Fast window and scriptable headless capture. Think of a CPU microarchitecture-aware `top`: inspect how efficiently the processor executes your workload, where cycles are being lost, and which hardware or OS conditions deserve investigation.

zen2top combines real AMD performance monitoring counters (PMCs), Win32 process and system telemetry, and host latency calibration. It connects the low-level numbers to practical optimization hypotheses, with evidence, confidence, historical trends and A/B comparisons.

## Why?

CPU utilization alone cannot explain why a workload is slow. Two threads can both be at 100% utilization while one retires instructions efficiently and the other spends much of its time waiting for memory, recovering from branch mispredictions or competing with its SMT sibling.

AMD Zen 2 exposes the hardware events needed to investigate these differences, but the counters have to be selected, multiplexed, interpreted and correlated with OS activity. zen2top brings that workflow into one tool:

| Question | What zen2top shows |
|---|---|
| Is the CPU doing useful work? | Instructions per cycle (IPC), instructions/s, cycles/s, effective clock, retiring and per-core activity. |
| Where might the cycles be going? | Estimated CPI breakdown: instruction fetch, branches, address translation, cache and DRAM, plus residual execution costs. |
| Is the workload memory-bound? | Cache hierarchy misses, demand versus hardware prefetch traffic, L3 hit/latency observations and TLB pressure. |
| Are threads fighting for resources? | CCX/SMT topology, per-thread CPU activity, affinity experiments, scheduler and synchronization indicators. |
| Is the OS or GPU holding things up? | Available process memory, paging, I/O, priority, GPU and presentation/frametime telemetry. |
| What should I optimize next? | Evidence-gated Advisor findings and healthy checks, with explanations and suggested investigation steps. |
| Did the change help? | Saved counter baselines, comparable metrics and reproducible headless JSON captures. |

No instrumentation or source changes to the profiled program are required for ordinary counter and OS telemetry.

## Requirements

- Windows 11 x64 and an AMD Zen 2 CPU (for example, desktop Ryzen 3000 Matisse). The hardware event definitions and CPI model are designed for Zen 2; other generations are not validated targets.
- [AMD uProf](https://www.amd.com/en/developer/uprof.html) with its profiling driver and `AMDuProfPcm.exe` for hardware counter collection. The executable is discovered through `ZEN2TOP_UPROF_PCM`, PATH or standard AMD installation directories.
- Sufficient Windows permissions for the requested counters, process inspection and ETW telemetry. Some operations need an elevated terminal.
- A Unicode-capable terminal such as Windows Terminal for the terminal dashboard.

For OS-only monitoring, use `--no-pmu`; AMD uProf is not needed in this mode. CPU hardware metrics remain unavailable.

## Installation

For Windows 11 x64 on Zen 2, get `zen2top-setup-x64-v3.exe` and `SHA256SUMS` from the same [GitHub Release](https://github.com/ondrejmalik/zenperfcountertui/releases) when available. Compare the installer hash with its entry before running it.

```powershell
Get-FileHash .\zen2top-setup-x64-v3.exe -Algorithm SHA256
```

Setup installs for the current user. Open **zen2top** in Start for the GPUI dashboard or **zen2top Terminal** for the TUI. A desktop shortcut and starting the window at sign-in are optional and off by default. Windows Settings → Apps → Installed apps removes the program. Install AMD uProf separately for hardware counters.

The portable downloads are `zen2top-windows-x64.exe` (terminal and headless) and `zen2top-window.exe` (GUI). The installer places the terminal executable under its usual name, `zen2top.exe`. Run shell commands from the install directory or add that directory to your PATH.

### Building from source

Build the terminal binary using stable Rust and the Windows MSVC build tools:

```powershell
git clone https://github.com/ondrejmalik/zenperfcountertui.git
cd zenperfcountertui
cargo install --path crates/zen2top-cli --locked
zen2top --help
```

Alternatively, build without installing:

```powershell
cargo build --release --locked -p zen2top-cli
.\target\release\zen2top.exe --help
```

To build the complete release bundle locally, install the Windows SDK, Python 3.11+ and Inno Setup 6.3+ and run the following from the repository root on Windows.

```powershell
rustup component add llvm-tools
python scripts/build_pgo_installer.py
```

The builder trains each executable separately and packages the optimized pair in `dist/`. See [Release engineering](docs/RELEASE.md) for profiling workloads, installer testing and publication.

If uProf is installed in a nonstandard location, set the path explicitly for your terminal session:

```powershell
$env:ZEN2TOP_UPROF_PCM = 'C:\path\to\AMDuProfPcm.exe'
```

## Quick start

```powershell
# Calibrate cache and memory latency assumptions on a quiet host (recommended)
zen2top --calibrate

# Live system-wide hardware and OS telemetry
zen2top

# Broad counter coverage; attach to a running process by name
zen2top --target my_app.exe --preset kitchen-sink

# Attach by PID and focus on address translation
zen2top --target 1234 --preset tlb-only

# OS-only monitoring without AMD uProf
zen2top --no-pmu
```

A named target in the interactive UI can be selected before the program starts; zen2top waits for it while continuing system-wide monitoring. Press `p` to choose another process or `d` to detach.

## Native Windows dashboard

Open `zen2top-window.exe` directly for a console-free system-wide session. To build it locally, use current stable Rust, Visual Studio C++ Build Tools and a Windows SDK with the resource and Direct3D shader compilers (`rc.exe` and `fxc.exe`).

```powershell
cargo build --release --locked -p zen2top-cli --features window --bin zen2top-window
.\target\release\zen2top-window.exe --no-pmu
.\target\release\zen2top-window.exe --target game.exe --interval-ms 500
```

Launch one session at a time when using hardware counters. The window accepts the interactive target, preset, packs, interval, smoothing, baseline and configuration flags. Use `zen2top.exe` for scriptable commands, overlays and headless capture. Standard CLI builds leave GPUI disabled.

The window keeps the terminal's tab order, keyboard shortcuts and dense layout. More screen space gives charts more pixels and tables more visible rows. Minimize to stop painting while collection continues. Click **Live** to pause sampling.

- Hover over a trace for the nearest sample and its values. Breaks indicate missing observations. Solid horizontal references mark the mean and dashed references mark a loaded baseline.
- Click a row to select it. Press Enter or double-click to open available detail views. Use the wheel or the scrollbar to navigate long lists.
- Use Ctrl+C to copy the hovered sample, hovered control text or selected row. Use Ctrl+plus, Ctrl+minus and Ctrl+0 to adjust or reset zoom. Zoom is bounded so the main controls stay visible.
- Press `?` for help or `q` to quit. Review all confirmation pages before approving a change. Esc cancels.

## Interactive dashboard

The keyboard- and mouse-driven terminal UI uses `ratatui` and `crossterm`. Its eight tabs progress from the overall performance picture to more focused views. Numeric shortcuts follow their displayed order.

| Tab | View | What it is for |
|---|---|---|
| 1 | Overview | IPC, retiring, throughput, effective GHz, exclusive CPI stack, rolling charts and optional per-core CCX/SMT strip. |
| 2 | uPipe & 6Q | Additive six-wide slot budget, independent dispatch-gate cycle stalls, and selectable rolling counter history. |
| 3 | Cache | Active cache and prefetch metrics across the L1/L2/L3 hierarchy and DRAM. |
| 4 | TLB | Instruction/data address translation, TLB misses and explicit Windows large-page configuration controls. |
| 5 | Memory | Target virtual address map, page-size evidence, module and allocator inspection, including read-only mimalloc telemetry where supported. |
| 6 | Advisor | Primary performance hypothesis, evidence, confidence, suggested actions and verified healthy conditions. |
| 7 | Threads | Thread activity, SMT sibling contention, affinity sandbox and available GPU/presentation telemetry. |
| 8 | Profiler | Live ETW on-CPU and off-CPU sampling, flat and call tree views, and on-demand IBS bursts where available. |

On Overview, select a stall or microarchitecture metric with Up/Down (or `k`/`j`), press Enter to inspect its own rolling history and Esc to return. The paired charts show IPC and dispatch stalls when the pipeline pack is active. Missing observations remain gaps. The solid reference line is the mean of the valid visible samples, and the dashed line is the saved baseline when available.

| Key | Action |
|---|---|
| `1`–`8`, Tab / Shift+Tab | Switch views (Tab follows the displayed order). |
| `p` / `d` | Pick a process / detach to system-wide mode. |
| `m` / `M` | Open metric pack and preset picker / cycle presets. |
| `i` | Select a sampling interval. |
| `w` | Cycle counter-weighted live sample smoothing (1–5 samples). |
| `b` | Baselines and capture settings (pin, timed capture, load or clear). |
| `c` | Toggle the CCX/SMT strip. |
| `s` (Overview) | Inspect source counters and metric availability. |
| `K` | Run host latency calibration. |
| Enter (Advisor) | Jump to the view associated with a selected finding. |
| `R` (Threads) | Revert affinity changes. |
| `?` / `q` | Help and glossary / quit. |

The browser-based [interactive prototype](prototype/zen2top_interactive_tui_prototype.html) is also included in the repository as a design reference; it is not the native live monitor.

## Hardware counter presets and metric packs

Zen 2 has six programmable core PMC slots per hardware counter group. zen2top combines related events into atomic metric packs, keeping dependent counters together, and packs them into the available groups. When more events are requested than fit simultaneously, uProf multiplexes groups over time. Fixed performance counters and separate L3 uncore events complement the core packs.

| Preset | Coverage | Zen 2 Plan & Default Rate | When to use it |
|---|---|---|---|
| `rtss` | Pipeline proxies, miss pressure, cache hierarchy, HWPF, decode and retirement | See `--print-presets` | Default for `--rtss` and `--traffic-monitor`; includes the six-resource pack (32/36 slots on Zen 2). |
| `kitchen-sink` | All core packs, including pipeline and six backend resource proxies | See `--print-presets` | Default for new TUI/headless configs; full diagnostic coverage (`all` alias). |
| `balanced` | Demand memory, L1/L2 cache hierarchy + L1D hit %, branches, dTLB and locks | See `--print-presets` | Routine monitoring without pipeline or queue counters. |
| `tlb-only` | iTLB, dTLB and exact retiring | 6/6 slots, 0-Mux, 125 ms (8.0 Hz) | Address translation and page-size experiments. |
| `mem-ccx-lab` | Demand L3/DRAM, dTLB and serialized locks | See `--print-presets` | Focused memory and synchronization experiments. |
| `micro-arch` | Op-cache/decode, store-to-load forwarding, splits and locks | 5/6 slots, 0-Mux, 125 ms (8.0 Hz) | Front-end and execution-side experiments. |
| `pipeline` | Micro-op queue empty, two backend token stall event groups, dispatched and retired operations | 6/6 slots, 0-Mux, 125 ms | Simultaneous pipeline proxy observations. |
| `backend-6q` | ROB, INT/AGU scheduler, load/store queues, FP scheduler and integer physical registers | 6/6 slots, 0-Mux, 125 ms | Focused independent resource stall observations. |

List the actual counter plans and group counts for the host:

```powershell
zen2top --print-presets
```

Or compose a custom selection using `--packs` (overrides the preset):

```powershell
zen2top --packs Branches,DcDemand,ExactRetiring
zen2top --packs OpCacheDecode,StlfSplits,CrossCcxLocks
```

The canonical packs are `DcDemand`, `DcHwpf`, `L1L2Dc`, `L1L2Ic`, `L2Hwpf`, `Branches`, `ItlbFull`, `DtlbFull`, `CrossCcxLocks`, `OpCacheDecode`, `StlfSplits`, `ExactRetiring`, `PipelineStalls` and `BackendQueues6`. The Zen 2 counter plan omits the unsupported dedicated cross-CCX fill event; topology evidence is not a substitute for a direct measurement of that event.

### Sampling rate

Use `--interval-ms` in interactive or headless mode; the same setting is accessible with `i` in the TUI.

```powershell
zen2top --preset kitchen-sink
zen2top --preset mem-ccx-lab --interval-ms 125
zen2top --headless --no-pmu --interval-ms 125 --duration 15
```

Kitchen Sink is the default for new configurations, and `rtss` is the default preset when `--rtss` is passed without `--preset` or `--packs`. Supported sampling intervals are 125, 128, 144, 150, 160, 192, 200, 240, 250, 256, 300, 400, 500, 750 and 1000 ms (1–8 Hz). The default rate follows the selected preset's actual core counter group count (125 ms / 8.0 Hz for one group, 128 ms / 7.8 Hz for two and four groups, 144 ms / 6.94 Hz for three groups, 160 ms / 6.25 Hz for five groups, and 150 ms / 6.67 Hz for six groups (five full 5 ms rotations)). Selecting a preset in the TUI resets the rate to its recommendation. The picker hides incompatible PMU rates and choices faster than the tested recommendation; OS-only mode offers all rates. Explicit CLI intervals override the recommendation, but must be available for the selected counter plan. The legacy `--interval 1` is equivalent to `--interval-ms 1000` and cannot be combined with it.

Requested sampling frequency is not a guaranteed delivery rate. Interactive TUI and `--rtss` modes stream live per-interval rows continuously via `AMDuProfPcm top` without per-second process restarts; bounded `--headless --duration` captures collect a single contiguous time-series run. Counter multiplexing and driver timer quantization can shift individual row durations slightly, so rates are computed from each sample's measured elapsed interval. Incompatible PMU requests fail explicitly. OS-only sampling avoids hardware multiplexing.

## RTSS OverlayEditor data sources (Windows)

zen2top can publish its live measurements to RivaTuner Statistics Server (RTSS) as fixed named Windows Performance Counters. RTSS can start first and recover the values when zen2top starts or restarts. You can add the sources to your own OverlayEditor layout and choose the colors, graphs, formatting, and polling period independently. It does not modify RTSS profiles or inject code into games.

1. Once, from an elevated 64-bit PowerShell with the Windows SDK and Visual Studio C++ Build Tools installed, run `powershell -NoProfile -File scripts/rtss/manage.ps1 Install` from the repository. This registers only the zen2top counter provider. To remove the registration, use the same command with `Uninstall`.
2. Start zen2top with `zen2top --rtss` (optionally `--target game.exe`, `--preset ...`, or `--interval-ms ...`). Use `zen2top --rtss --headless` to publish the same measurements without the dashboard, until Ctrl+C or an optional `--duration <SEC>` elapses.
3. Generate a source-only file with `zen2top --rtss-export-sources zen2top-sources.ovl`. In RTSS, enable/open **Setup > Plugins > OverlayEditor.dll**, then use **Layouts > Merge** (Ctrl+M) and select the file. It adds preconfigured data sources, not any visual layers. Save and reopen the merged layout to refresh the counter queries. Save your existing layout separately before merging if you want to keep an untouched copy. Add the imported values to your text and graph layers as desired.
4. Load a bundled layout from [scripts/rtss/overlays](scripts/rtss/overlays), or migrate an older custom layout with `scripts/rtss/migrate-singleton.ps1 old.ovl new.ovl`. For manual sources, select object `zen2topMetrics`, then the named counter (e.g. `PMU_IPC`), with no instance name. Enable **Dynamic** and set the correction formula to `x / (1000 * (x < 1099511627776.0))`. Keep the additional `Memory\Available Bytes` keepalive source so RTSS clears measurements when zen2top exits. See the [RTSS setup guide](scripts/rtss/README.md) for details.

Metric names identify their units and scope. Examples include `PMU_IPC`, `PMU_CPI`, `PMU_MInst_s`, `PMU_effective_GHz`, `PMU_L3_hit_pct`, `PMU_L3_latency_ns`, `PMU_DRAM_demand_MPKI`, `Host_CPU_busy_pct`, `Host_GPU_3D_pct`, and `Observed_frametime_avg_ms`. `Target_` metrics refer to an attached process (memory values are the latest successful observation), `Host_` metrics describe the host (GPU is the busiest 3D engine), and `PMU_` core metrics cover the sampled logical CPUs (the target's affinity when attached), not exclusively the target's execution. Shared L3 measurements cover the reported CCXs. `Observed_` frame metrics follow the ETW capture scope.

All metric names are registered even when zen2top is not running. Missing measurements use a reserved raw marker that the exported formula maps to unavailable, never zero. RTSS raw lifetime statistics (before correction) can include that marker; use corrected graph/sliding-window statistics instead. Measurements are rounded to three decimal places by the provider. `PMU_held` indicates whether the PMU values are cached while waiting for the next measurement. RTSS controls the graph history and refresh rate; polling faster than zen2top samples does not produce additional measurements. Pausing, changing the target or sampling settings, and exiting clear outdated sources. Headless RTSS streaming is distinct from standalone JSON captures.

## How the CPI stack and Advisor work

The Overview aligns modeled FETCH/DATA miss pressure (CPI) with independently observed FE/BE stalls (% cycles), followed by a separate six-wide slot budget. Press `2` (or `v` on Overview) for the uPipe & 6Q tab. Use Up/Down or click a resource row to change the rolling history immediately; Enter expands the graph and Esc returns. The standalone `pipeline` preset collects FE, backend and dispatched/retired operation counters in one group. For resource drill-down use `backend-6q`, or collect everything with Kitchen Sink.

The six-wide budget is an operation-count proxy with one denominator, six times measured active cycles. Retired slots + excess dispatched slots (Flush) + undispatched slots sum to 100% when the underlying counts are consistent. The existing SPEC metric remains excess dispatched operations divided by dispatched operations; it is printed separately, not stacked into the cycle rail. Missing exact retirement or dispatch counts, or inconsistent multiplexed estimates, make the slot budget unavailable. A briefly held TUI budget is explicitly marked and never exported as a fresh observation. The ~55% reference is a practical workload guide, not a hardware ceiling. Low full-cycle FE/BE stall rates alongside unused slots may reflect partial-width dispatch, dependencies or unmeasured stalls; the qualitative cue is not a measured attribution of individual slots.

On the opposing stall rail, cyan grows from the left (FE), and solid red grows from the right (BE lower estimate), with a dim/hatch extension to BE upper. Purple indicates graphical collision on the common ruler, not a direct measurement of coincident stalls. A gap does not prove that the core was unstalled. The detailed 6Q rates use independent 0–100% cycle rulers and may overlap; rates exceeding BE upper can expose mux/window inconsistency.

Zen 2 does not support native top-down slot accounting. Micro-op queue-empty cycles (A9) are a frontend proxy, not a complete measure of lost frontend slots. AE/AF token stall events can overlap; when both are observed over comparable cycles, the union of observed backend events (not total backend stalls) is bounded by max(AE, AF) and min(100%, AE + AF). With multiplexing those are estimates rather than proven bounds on simultaneous cycles. SPEC is the excess dispatched-operation fraction, not stalled cycles or a direct count of mispredictions. Resource token stalls are not queue occupancy. The wider AF/7F and resource masks follow the Matisse-specific PPR 56176 Rev 3.06 as transcribed in Linux amdzen2/other.json, rather than the older generic Family 17h table. AF/20 is retire tokens, AF/40 is SC AGU, AF/5F combines non-retirement AF bits. The installed uProf catalog and Rome PPR disagree, but direct measurements on a Ryzen 5 3600X confirm that AF/20 responds strongly to reorder-window pressure and AF/7F captures the missing backend pressure. See the [hardware mask sweep](docs/benchmarks/dispatch-mask-validation.md) for measurements and limitations. New raw identities keep historical AF/08 and combined-PRF data from being presented as the wider metrics. DirectL2Hits collects demand L2 fills and instruction L2 requests separately. The retirement-width reference is a utilization proxy, not a mutually exclusive slot category. See the [Zen 2 event catalog](https://lists.openwall.net/linux-kernel/2020/03/16/1170) and [frontend event correction](https://lkml.rescloud.iu.edu/2403.3/04211.html).

The Advisor uses observed A9 queue-empty cycles per instruction to qualify frontend bottleneck verdicts when the pipeline pack is selected; high modeled pressure alone does not establish starvation.

Headless reports expose `summary.pipeline_stalls` and `summary.backend_queues6` with null for unavailable observations. RTSS and TrafficMonitor publish the same underlying metrics; TrafficMonitor's independent `zen2top_pipeline_stalls` item can sit beside its existing miss-pressure bar. A high modeled L3+ pressure with low queue-empty cycles is consistent with latency overlap or backpressure; it cannot prove the specific tier was absorbed by the ROB.

zen2top turns raw counter deltas into normalized metrics such as IPC, CPI and MPKI (misses per thousand instructions). For example:

- `IPC = retired instructions / active cycles` describes throughput while the core is active.
- `CPI = active cycles / retired instructions` describes the average cycles per instruction.
- `MPKI = event count × 1000 / retired instructions` describes the frequency of misses or other selected events, independently of instruction volume.

The CPI stack combines counter observations with calibrated or configured latency assumptions and separates overlapping cache tiers where evidence allows. Its categories estimate how much different events contribute to execution cost. The Opposing Bookends bar anchors FETCH (`L3+` outer gold, `L2` inner stepped/hatched cyan) to the left wall and DATA (`DRAM` outer rose, `L3` orange, `L2` inner stepped/hatched mint) to the right wall on a discrete linear CPI scale (`1.0c` / `2.5c` / `4.0c` in TUI with `g` to lock/cycle, `1.0c` / `2.5c` in RTSS and TrafficMonitor, with hysteresis), with a fused control rail underneath (`iTLB` teal + `dTLB` lime growing from the left, `BR` purple growing from the right) and 5-second rolling-average ghost ticks (`┃`). Every stall tier uses unified "served-by" naming (`L1i→L2 fill`, `L1d→L2 fill`, `L3+`, `L3`, `DR`), inline percentages appear inside the bar segments, and a clean cache-hit strip beneath shows `L2i Hit %`, shared `L3 Hit %`, `L2d Hit %`, and `L1d Hit %` so L1→L2 spills and L3→L2 rescues are never confused. Overview's colored Bound label reports the largest summed group and its share of the known modeled CPI, not a measured exclusive bottleneck. Partial coverage is labeled; ties show MIXED, and missing evidence never implies a bottleneck. Family 17h does not expose an independent cross-CCX fill counter, so its unsupported row is hidden while serialized-lock measurements remain available. L2 and L3 are unified caches; these labels describe request paths, not separate instruction/data caches. The aggregate model excess (`Exc`) is max(0, modeled CPI minus actual CPI), displayed as a percentage of known modeled CPI; it may reflect OoO/MLP overlap, speculative traffic or latency/model error. `L3+` denotes instruction L2 misses priced at an assumed L3 latency, not measured L3 instruction hits; `L3` on the Data side includes demand LLC/peer refills. A partial selection is a partial model, and residual CPI is not proof of a specific execution bottleneck. Retiring can also be estimated when the exact retiring pack is not selected.

The Advisor evaluates hardware and OS signals together, requiring sufficient samples and activity before drawing supported conclusions. Findings include observed values, the reasoning behind the diagnosis, confidence, possible actions and, where available, estimated gain. The engine can withhold a verdict when the evidence is incomplete, report healthy observations, or suggest collecting a more focused preset. Its gain estimates are hypotheses for testing, not guaranteed speedups.

For example, high demand DRAM MPKI with low IPC suggests investigating locality or dependent memory accesses. A different workload with high branch MPKI and a low memory stall contribution suggests a branch-focused investigation. Compare against a baseline and repeat with a narrower counter selection to test the hypothesis.

## Headless profiling and automation

Headless mode runs a bounded capture without opening the TUI. It supports system-wide monitoring, attachment to an existing process, and launching a workload with optional warmup and affinity.

```powershell
# System-wide capture to stdout (JSON)
zen2top --headless --preset kitchen-sink --duration 15

# Capture an existing process to a file
zen2top --headless --target my_app.exe --preset kitchen-sink --duration 30 --json-report report.json

# Launch a benchmark, pin it to logical CPU 4, and pass workload arguments
zen2top --headless --launch .\benchmark.exe --affinity 0x10 --warmup 2 --duration 15 --json-report run.json -- --iterations 1000000

# OS-only capture (no hardware PMCs)
zen2top --headless --no-pmu --target 1234 --duration 15 --json-report os.json
```

The affinity mask is a nonzero Windows logical processor bitmask (decimal or hexadecimal, single processor group), applied before a launched child executes. Launch mode owns the child: a workload still running at the capture deadline is terminated and reaped. An attached existing process is not owned by zen2top.

The versioned JSON report contains capture metadata (including actual elapsed time, sample count, preset, counter plan and evidence-gate status), target information, performance summaries, available Win32/ETW observations, Advisor findings and optional baseline/profiler fields. Unavailable observations are represented explicitly rather than assumed healthy or zero.

| Exit code | Meaning |
|---|---|
| 0 | Capture completed and report written. |
| 1 | Invalid arguments or runtime failure. |
| 2 | Target unavailable or exited before valid samples were collected. |
| 3 | PMC hardware occupied by another collector. |

A successful capture does not imply the Advisor found no performance problems; inspect the JSON evidence and findings. The function profiler is planned; `--include-profiler` requests available profiler data/status rather than enabling a working stack sampler.

### A/B comparisons

Record a representative baseline, change one aspect of the workload (for example, a compiler option, allocation strategy or CPU affinity), then repeat under comparable conditions:

```powershell
zen2top --headless --preset kitchen-sink --launch .\baseline.exe --duration 30 --save-baseline baseline.json --json-report before.json
zen2top --headless --preset kitchen-sink --launch .\candidate.exe --duration 30 --baseline baseline.json --json-report after.json
```

Baselines store raw cumulative counters and capture metadata. Comparable metrics can be recomputed and compared; incompatible or missing evidence must not be interpreted as a measured improvement. Keep the input, processor placement, counter plan, sampling conditions and warmup consistent, and repeat runs to reduce noise.

### CLI reference

| Flag | Description |
|---|---|
| `--target <NAME_OR_PID>` | Attach to a process. |
| `--headless` | Capture and emit JSON without interactive UI; with `--rtss` or `--traffic-monitor`, stream live metrics without the TUI. |
| `--launch <EXE>` | Start a child for headless capture; child arguments follow `--`. |
| `--affinity <MASK>` | Pin a launched child before execution. |
| `--warmup <SEC>` | Wait before sampling a launched child. |
| `--duration <SEC>` | Headless capture length (default 15); optional time limit for RTSS headless streaming (otherwise runs until Ctrl+C). |
| `--preset <SLUG>`, `--packs <CSV>` | Select hardware counter coverage. |
| `--interval-ms <MS>`, `--interval <SEC>` | Request a sampling interval. |
| `--smooth <1..5>` | Counter-weighted rolling smoothing window in samples (default 1; also cycleable via `w` in the TUI). |
| `--no-pmu` | Collect OS telemetry without hardware PMCs. |
| `--rtss` | Publish fixed named Windows performance counters for RTSS, supporting late startup and restart (one-time registration required). |
| `--traffic-monitor` | Publish live PMU and host metrics over shared memory for the [TrafficMonitor taskbar plugin](scripts/traffic_monitor/README.md) (combinable with `--rtss`). |
| `--rtss-export-sources <FILE>` | Export a source-only `.ovl` file with the names, units, and formulas for merging into an existing RTSS layout. |
| `--baseline <PATH>`, `--save-baseline <PATH>` | Load or save a baseline. |
| `--json-report <PATH>` | Write headless JSON to a file (omit or use `-` for stdout). |
| `--calibrate` | Measure host latencies and save configuration. |
| `--config <PATH>` | Use a specific TOML configuration file. |
| `--symbols <PATH>` | Load a `.zen2sym.json` symbol sidecar. |
| `--print-presets` | List canonical presets as JSON. |
| `--unlock-pmc` | Interactively inspect/confirm eviction of an eligible PMC occupant. |

## Configuration and calibration

Configuration is loaded from `--config`, then `ZEN2TOP_CONFIG_HOME/config.toml`, then `%APPDATA%\zen2top\config.toml` (or local `config.toml` if no app data directory is available).

Run `zen2top --calibrate` on a quiet machine to measure cache and unloaded DRAM latency assumptions for the CPI model. Calibration is not a workload benchmark. Recalibrate when changing relevant hardware or memory configuration. A custom file can also set the default preset and Advisor evidence thresholds, for example:

```toml
default_preset = "kitchen-sink"

[advisor]
min_samples = 10
min_avg_c0_pct = 10.0
min_inst_per_sec = 1500000000.0
```

```powershell
zen2top --config .\config.toml
zen2top --calibrate --config .\config.toml
```

## Caveats and troubleshooting

- **Counter scope:** uProf core/L3 counters describe hardware activity on the observed CPUs/CCXs. Attaching a process supplies target-specific OS observations and enables affinity-aware analysis, but other work on those CPUs can contribute to the counters. They are not per-function or exclusive per-process counts.
- **Model limits:** Zen 2 does not provide Zen 4-style top-down pipeline accounting. CPI contributions, retiring estimates and potential gains are model-dependent; missing inputs, overlapping stalls, SMT and out-of-order execution limit attribution.
- **Multiplexing:** different groups are measured in different time slices. Rapidly changing workloads can produce noisy ratios; use longer runs or focused packs and avoid comparing incompatible baselines.
- **PMC ownership:** close other hardware profilers before sampling. Headless mode reports contention without evicting other collectors. If appropriate, run `zen2top --unlock-pmc` and review the confirmation. Never assume a reset or eviction is harmless to another capture.
- **Unavailable telemetry:** insufficient permissions, unsupported events, driver failures or missing process/allocator data can limit the report. Try `--no-pmu` to isolate OS collection issues; it does not replace the missing hardware metrics.
- **System changes:** ordinary monitoring and allocator inspection are read-only. Affinity experiments and the explicit IFEO large-page controls change process or Windows settings; review confirmations and restore settings when finished.

## Architecture and development

The Rust workspace separates counter math and diagnostic rules from Windows-specific collection and presentation:

| Crate | Responsibility |
|---|---|
| [`zen2top-core`](crates/zen2top-core) | Metric packs, counter parsing, CPI model, calibration configuration, baselines and Advisor rules. |
| [`zen2top-platform`](crates/zen2top-platform) | AMD uProf integration, PMU coordination, Win32/ETW collection, topology, allocator inspection and capture pipeline. |
| [`zen2top-cli`](crates/zen2top-cli) | Command-line interface, JSON capture entry point and interactive dashboard. |

The TUI and GPUI window share session setup, telemetry, controls and diagnostic rules. See [GOALS.md](GOALS.md) for the roadmap and [architecture rules](docs/ARCHITECTURE_RULES.md) for the technical design.

```powershell
cargo test --workspace
cargo test --locked -p zen2top-cli --features window
cargo clippy --workspace --all-targets
python scripts/ci.py all
```

To time 1920×1080 layout and chart path generation with the TUI's synthetic counter stream, run the replay below. It excludes text shaping, GPU presentation and live sampling.

```powershell
cargo test --locked -p zen2top-cli --lib --features window --release measure_dashboard_layout -- --ignored --nocapture
```

On Windows, compare the same target, packs and interval in separate TUI and window runs. Check CPU use, GPU activity and target frame times while visible, paused and minimized. Restore the window and verify that the history advanced during minimization. Check the process picker and confirmation dialogs after changing DPI or resizing.

See [CONTRIBUTING.md](CONTRIBUTING.md) and [TESTING.md](TESTING.md) for development and hardware validation. AI contributors should follow [AGENTS.md](AGENTS.md).

## License

MIT, as declared in the workspace manifest.
