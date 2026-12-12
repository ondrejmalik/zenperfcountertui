# TrafficMonitor taskbar plugin

`zen2top --traffic-monitor` publishes live PMU and host telemetry over a
lock-free Windows shared-memory mapping (`Local\zen2top-traffic-monitor-v1`)
read by the native TrafficMonitor plugin `zen2topTrafficMonitor.dll`
(TrafficMonitor API v6 / v1.85.1, 64-bit).
The legacy mapping retains its v2, 248-byte ABI. The new pipeline proxy uses a
separate 64-byte v3 payload (`Local\zen2top-traffic-monitor-v1-pipeline`).
Old plugins can still read the legacy mapping from new publishers; new plugins
can display the legacy bar with the pipeline bar unavailable on old publishers.

## Build and install

Run from the repository root in native 64-bit PowerShell (requires Visual
Studio x64 C++ Build Tools and a Windows 10/11 SDK):

```powershell
# Build target/traffic-monitor/zen2topTrafficMonitor.dll only:
.\scripts\traffic_monitor\manage.ps1 Build

# Elevated: build, install into TrafficMonitor\plugins, enable default taskbar
# items (Stall Stack and Pipeline Stalls bars, IPC, L3 hit %), exclude TrafficMonitor.exe from RTSS
# hooking, and restart TrafficMonitor:
.\scripts\traffic_monitor\manage.ps1 Install

# Elevated: remove the plugin and its taskbar entries:
.\scripts\traffic_monitor\manage.ps1 Uninstall
```

## Run zen2top

```powershell
# TUI + TrafficMonitor taskbar publishing:
zen2top --traffic-monitor

# Headless background publishing (runs until Ctrl+C, or for --duration seconds):
zen2top --traffic-monitor --headless

# Publish to both RTSS and TrafficMonitor simultaneously:
zen2top --rtss --traffic-monitor --headless
```

Like `--rtss`, `--traffic-monitor` defaults to the `rtss` preset (26 core PMCs,
5 mux groups, including pipeline proxy counters) unless
`--preset` or `--packs` is passed.

## Taskbar items

By default, `Install` enables:

- `zen2top_stalls` — custom-drawn Opposing Bookends Stall Stack mini-bar (`FETCH` left: `L3+` gold + crisp diagonal-hatched half-height `L2` cyan; `DATA` right: `DR` rose + `L3` orange + diagonal-hatched half-height `L2` mint; 5s ghost ticks; gear-tinted `1.0c`/`2.5c` frame; fused `TLB`/`BR` rail underneath).
- `zen2top_pipeline_stalls` — independently selectable pipeline-pressure proxy.
  Cyan FE and orange partial BE rails each have their own 0–100% scale.
  Solid orange is the lower bound on observed backend resource stall cycles;
  the striped extension marks the optional upper bound on the union of the
  observed AE/AF resource stall events only. Neither measures complete
  backend stalls. The thin purple SPEC rail shows the separate speculation operations
  proxy. These readings have different meanings and are not normalized to
  a 100% stack or represented as Intel-style execution slots. A dashed neutral
  rail means unavailable or stale, and an empty rail means a measured zero.
- `zen2top_ipc` — live instructions per cycle (`IPC`).
- `zen2top_l3_hit` — live L3 cache hit rate (`L3`).

Hovering over TrafficMonitor's taskbar window shows a full breakdown tooltip
with active gear ceiling, group CPI + shares, L2i/L2d hit rates and independent
pipeline proxy percentages (including bounds on observed AE/AF resource
stalls when available).
Additional metrics (`CPI`, `OpC`, `L1D`, `L2D`, `L2I`, `Ret`, `DRAM`, `L3ns`,
`GHz`, `Bnd`) can be toggled from TrafficMonitor's right-click **Display
Settings** menu.

## Preventing RTSS from hooking TrafficMonitor

TrafficMonitor renders its taskbar window with Direct2D/DXGI, so RTSS can
inject `RTSSHooks64.dll` into `TrafficMonitor.exe` unless excluded. `Install`
writes `Profiles\TrafficMonitor.exe.cfg` with `[Hooking] EnableHooking = 0`
inside the RTSS installation directory and restarts TrafficMonitor so RTSS no
longer attaches to the taskbar tray.
