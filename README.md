<img src="prototype/assets/icon.svg" width="56" height="56" alt="zen2top icon">

# zen2top (ZENperfCounterTUI)

[![CI](https://github.com/ondrejmalik/zenperfcountertui/actions/workflows/ci.yml/badge.svg)](https://github.com/ondrejmalik/zenperfcountertui/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/ondrejmalik/zenperfcountertui?label=release)](https://github.com/ondrejmalik/zenperfcountertui/releases)
[![Download Site](https://img.shields.io/badge/downloads-GitHub%20Pages-5fb4c9.svg)](https://ondrejmalik.github.io/zenperfcountertui/)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](#license)
[![Platform](https://img.shields.io/badge/platform-Windows%2011%20x64-blue.svg)](#requirements)

Hardware performance monitor and bottleneck advisor for **AMD Zen 2 on Windows 11**. Shipped as a dual-PGO (`x86-64-v3`, fat LTO, LLD, ext-TSP) Windows suite with a **native GPUI window**, a **terminal TUI**, **RTSS in-game overlays**, and **scriptable headless JSON capture**.

**[Download from GitHub Pages](https://ondrejmalik.github.io/zenperfcountertui/)** · **[GitHub Releases](https://github.com/ondrejmalik/zenperfcountertui/releases)** · **[Full Guide & CLI Reference](docs/GUIDE.md)**

---

## Views

### Native GPUI Window (`zen2top-window.exe`)

Console-free desktop dashboard with matching TUI layout: clickable CCX/SMT strip, live IPC & dispatch-stall plots, opposing CPI pressure, `STALLS observed` opposing bar, 6-wide slot budget, cache-hit strip, and 2×3 backend resource pressure gauges.

![zen2top native GPUI window preview (sample replay data)](docs/assets/gui-preview.svg)

### Terminal TUI (`zen2top.exe`)

Low-overhead Windows Terminal dashboard sharing the same eight diagnostic tabs (`1 Overview` – `8 Profiler`), keyboard shortcuts, CCX/SMT scope locking, and hardware counter safety guards.

![zen2top terminal TUI preview (sample replay data)](docs/assets/tui-preview.svg)

### RTSS Overlay (`zen2top --rtss`)

In-game RivaTuner Statistics Server edge and centered layouts powered by the singleton Windows performance counter provider — see [RTSS setup guide](scripts/rtss/README.md) and [bundled overlays](scripts/rtss/overlays/README.md).

![zen2top RTSS boxed overlay preview (sample replay data)](docs/assets/rtss-overlay-preview.svg)

---

## What it measures

| Area | Highlights |
|---|---|
| Throughput & slots | IPC, CPI, Retiring %, Flushed slots, 6-wide dispatch slot budget, effective GHz |
| Pipeline stalls | Opposing FE vs BE cycle stall bounds, 6 backend resource queues (`LQ`, `SQ`, `INT/AGU`, `FP`, `ROB`, `IntPRF`) |
| Memory & cache | Exclusive CPI stack, L1/L2/L3 hit rates, DRAM demand vs hardware prefetch split, calibrated latencies |
| Topology & threads | Per-CCX summary, physical/SMT sibling strip (`⇄` both active), affinity experiments, ETW/IBS profiler |
| Overlays & automation | RTSS provider, TrafficMonitor plugin, saved A/B baselines, headless JSON reports |

## Requirements

- **Windows 11 x64** on an **AMD Zen 2** CPU (e.g., Ryzen 3000 Matisse; other generations are not validated targets).
- **[AMD uProf](https://www.amd.com/en/developer/uprof.html)** (`AMDuProfPcm.exe` + driver) for hardware PMCs. Use `--no-pmu` for OS-only telemetry without uProf.
- **Unicode terminal** (e.g., Windows Terminal) for `zen2top.exe`.

## Install

Download `zen2top-setup-x64-v3.exe` and `SHA256SUMS` from the **[download page](https://ondrejmalik.github.io/zenperfcountertui/)** or **[GitHub Releases](https://github.com/ondrejmalik/zenperfcountertui/releases)**:

```powershell
Get-FileHash .\zen2top-setup-x64-v3.exe -Algorithm SHA256
```

The per-user installer places both **zen2top** (`zen2top-window.exe`) and **zen2top Terminal** (`zen2top.exe`) in Start Menu, with optional desktop and sign-in shortcuts (off by default). Portable binaries (`zen2top-window.exe`, `zen2top-windows-x64.exe`) are also attached to every release.

## Quick Start

```powershell
# Calibrate cache/DRAM latencies on a quiet host
zen2top --calibrate

# Launch terminal dashboard (system-wide)
zen2top

# Attach to a process with broad counter coverage
zen2top --target my_app.exe --preset kitchen-sink

# OS-only monitoring without AMD uProf
zen2top --no-pmu

# Publish live counters to RTSS overlay
zen2top --rtss
```

Launch `zen2top-window.exe` directly for the native GUI (`zen2top-window.exe --no-pmu` or `--target game.exe --interval-ms 500`). Run one hardware-counter session at a time.

## Documentation

- [Full Guide, Tabs, Keyboard Controls & CLI Reference](docs/GUIDE.md)
- [RTSS Overlay Setup](scripts/rtss/README.md) & [Layout Reference](scripts/rtss/overlays/README.md)
- [TrafficMonitor Plugin](scripts/traffic_monitor/README.md)
- [Building, Dual-PGO & Release Engineering](docs/RELEASE.md)
- [Hardware Validation & Testing](TESTING.md) · [Architecture Rules](docs/ARCHITECTURE_RULES.md)

## License

MIT — see workspace `Cargo.toml`.
