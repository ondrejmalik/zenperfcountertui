<img src="assets/icon.svg" width="64" height="64" alt="">

# ZENperfCounterTUI

Created in [T3 Code](https://t3.codes).

## Sampling rate

Use `--interval-ms` in both interactive and headless mode, for example:

```powershell
zen2top --interval-ms 100 --preset kitchen-sink
zen2top --headless --interval-ms 100 --duration 5 --preset kitchen-sink
zen2top --headless --no-pmu --interval-ms 10 --duration 5
```

Supported intervals (ms): `10`, `16`, `20`, `25`, `30`, `40`, `50`, `60`, `80`, `100`, `120`, `125`, `200`, `240`, `250`, `500`, `1000`, `2000`, `5000` (100 Hz down to 0.2 Hz).
Press `i` in the interactive UI or settings to choose a sampling interval; use the arrow keys and Enter to apply it, or Escape to cancel.
The defaults are 500 ms interactive and 1000 ms headless. The legacy `--interval 1|2|5` remains supported and cannot be combined with `--interval-ms`.

These are requested sampling rates, not a guarantee of hardware data delivery at that rate. Very short windows may be limited by the uProf driver and counter multiplexing; use longer windows or fewer metric packs for reliable counter ratios. For example, try 100 ms or 200 ms with four mux groups, or 120 ms or 240 ms with three. Hardware samples are collected in batches, and incompatible fast PMU requests produce an explicit error. Use `--no-pmu` for OS-only sampling at any supported interval.

## Overview metric history

On Overview (1), use Up/Down (or k/j) to select a stall or microarchitecture metric, Enter to view its history, and Escape to return. Each row has its own rolling history; the Top Stall graph changes which history it displays when the leading stall changes. Missing observations remain gaps. The solid reference line is the mean of the valid samples visible in the chart; the dashed reference is the saved baseline, when available.

FOR AI Contributions read AGENTS.md
