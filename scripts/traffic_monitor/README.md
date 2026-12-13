# TrafficMonitor taskbar plugin

`zen2top --traffic-monitor` publishes live PMU and host telemetry over a
lock-free Windows shared-memory mapping (`Local\zen2top-traffic-monitor-v1`)
read by the native TrafficMonitor plugin `zen2topTrafficMonitor.dll`
(TrafficMonitor API v6 / v1.85.1, 64-bit).
The legacy mapping retains its v2, 248-byte ABI and the independent pressure
proxy retains its 64-byte v3 payload (`Local\zen2top-traffic-monitor-v1-pipeline`).
The 144-byte v4 slot extension (`Local\zen2top-traffic-monitor-v1-pipeline-slots`)
adds exact retiring, flush, undispatched and resource stall readings. All three
are published together. Installed older plugins can still read v2/v3 without
restarting to resize their views; new plugins fall back to v3 pressure with
unavailable slot budget when running an older publisher. Missing readings are NaN.

## Build and install

Run from the repository root in native 64-bit PowerShell (requires Visual
Studio x64 C++ Build Tools and a Windows 10/11 SDK):

```powershell
# Build target/traffic-monitor/zen2topTrafficMonitor.dll only:
.\scripts\traffic_monitor\manage.ps1 Build

# Build and run native GDI pixel/geometry tests without installing:
.\scripts\traffic_monitor\manage.ps1 Test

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
- `zen2top_pipeline_stalls` — independently selectable 104×24 pipeline-pressure
  item using the same frame and bottom rail as the CPI item. Cyan FE grows from
  the left, while solid red partial BE grows from the right. Orange hatching
  extends BE to the upper bound on the observed AE/AF resource-stall union.
  Purple hatching marks the graphical collision with the BE lower bound;
  dark purple stripes on cyan distinguish collision with its uncertain extension.
  The cycle proxies are independent and do not measure a complete causal partition.
  The separate three-pixel bottom rail shows exact retiring slots (green), excess
  dispatch/flush slots (purple), and the undispatched remainder on the track.
  Raw SPEC operations remain available in the tooltip. Dashed neutral regions
  mean unavailable or stale; an empty valid region means measured zero.
- `zen2top_ipc` — live instructions per cycle (`IPC`).
- `zen2top_l3_hit` — live L3 cache hit rate (`L3`).

Hovering over TrafficMonitor's taskbar window shows a compact summary of
IPC/CPI, independent pipeline proxy percentages (BE* is partial), raw SPEC
operations, the slot budget, top observed resource, modeled group CPI and
cache hit rates. Incomplete CPI tiers retain N/A rather than contributing
fake zero shares. The plugin limits its tooltip to 320 characters to leave
room for the host and other plugins within TrafficMonitor's 1024-character
combined tooltip limit (upstream issue #2413). Use zen2top's TUI for full
breakdowns.
Additional metrics (`CPI`, `OpC`, `L1D`, `L2D`, `L2I`, `Ret`, `DRAM`, `L3ns`,
`GHz`, `Bnd`) can be toggled from TrafficMonitor's right-click **Display
Settings** menu.

## Preventing RTSS from hooking TrafficMonitor

TrafficMonitor renders its taskbar window with Direct2D/DXGI, so RTSS can
inject `RTSSHooks64.dll` into `TrafficMonitor.exe` unless excluded. `Install`
writes `Profiles\TrafficMonitor.exe.cfg` with `[Hooking] EnableHooking = 0`
inside the RTSS installation directory and restarts TrafficMonitor so RTSS no
longer attaches to the taskbar tray.
