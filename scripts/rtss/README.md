# Windows performance counters for RTSS

The RTSS provider uses the singleton counterset `zen2topMetrics`,
with one permanently named counter per metric and no instance names. Its
registered counter IDs are append-only. This avoids the legacy multi-instance
provider's problem with some RTSS PDH handles remaining bound to missing
instances when zen2top starts after RTSS.

## Install the provider

Run these commands from the repository root in native 64-bit PowerShell. A
Windows 10/11 SDK with `ctrpp.exe` and `rc.exe`, and Visual Studio C++ Build
Tools, are required. The script discovers the installed tools automatically.

```powershell
# Build the resource DLL without registering anything.
.\scripts\rtss\manage.ps1 Build

# Once, from an elevated PowerShell:
.\scripts\rtss\manage.ps1 Install

# Update an existing registration after a zen2top schema change (close zen2top first):
.\scripts\rtss\manage.ps1 Upgrade

# Optional: remove this provider's registration, also elevated.
.\scripts\rtss\manage.ps1 Uninstall
```

The build produces `target/rtss-singleton/zen2top-singleton.dll`. Install
copies the manifest and resource-only DLL into
`%ProgramFiles%\zen2top\rtss-singleton` and registers the manifest using native
`lodctr.exe`. The resource location is independent of the checkout. Use
`Upgrade` for an already registered manifest.
Uninstall uses only this provider's GUID and leaves the resource files in
place. Upgrade builds resources before unregistering the previous provider,
backs up its installed files and restores them if registration fails.
None of these actions modifies RTSS profiles or layouts.

The registration stays installed even when zen2top is not running. Check it
with `typeperf -q zen2topMetrics`, which should list all 83 named counters.
No zen2top service or startup task is needed.

## Run zen2top

```powershell
zen2top --rtss
zen2top --rtss --headless
zen2top --rtss --headless --duration 60
```

The first command opens the TUI and publishes metrics. Headless publishing
runs continuously until stopped (Ctrl+C), or for the requested number of
seconds when `--duration` is supplied. RTSS can be started before zen2top;
values are supplied only while zen2top is running.

## OverlayEditor setup

The [bundled overlays](overlays/README.md) already use the singleton provider.
The old multi-instance provider is no longer supported. To convert an existing
legacy text `.ovl` layout without overwriting it:

```powershell
.\scripts\rtss\migrate-singleton.ps1 existing.ovl existing-singleton.ovl
```

Load the converted layout once in OverlayEditor. Keep it alongside the
original if the layout references relative images or other assets. Migration
preserves layer definitions, source names, formulas and unrelated sources.

For bulk source setup, generate a source-only layout:

```powershell
zen2top --rtss-export-sources singleton-sources.ovl
```

OverlayEditor's **Layouts > Merge** (`Ctrl+M`) merges its external sources
into an existing layout without adding visual layers. Use Merge, rather than
Import, because Import extracts a packed overlay container to disk.

For manual setup, add a Windows performance counter source, select object
`zen2topMetrics` and the desired named counter, leave the instance unset,
enable dynamic mode, and use the correction formula
`x / (1000 * (x < 1099511627776.0))`. Select the source's display name, units
and precision as desired.

```ini
[General]
Sources=2
Layers=0

[Source0]
Provider=PerfCounter
Name=zen2top IPC
Units=
Format=%.3f
Formula=x / (1000 * (x < 1099511627776.0))
ObjectName=zen2topMetrics
CounterName=PMU_IPC
Dynamic=1

[Source1]
Provider=PerfCounter
Name=zen2top PDH keepalive
ObjectName=Memory
CounterName=Available Bytes
Dynamic=1
```

Both migration and source export add the unused `Memory\Available Bytes`
source shown above. Do not remove it: RTSS invalidates unavailable counters
only when its aggregate PDH query succeeds, so a continuously available
system counter prevents stale display on publisher shutdown. If registering
the provider for the first time, reopen OverlayEditor if the object is absent
from its source list.

## Counter contract and limitations

- Provider GUID: `{68D42D12-06D9-4B3A-8AD7-A250B219F7D3}`
- Counterset GUID: `{D2FC5D07-690B-4ED6-A9E3-90CFF06BDE23}`
- Counter type: `PERF_COUNTER_LARGE_RAWCOUNT`; default scale: `-3`
- Counter paths: `\zen2topMetrics\<metric_name>`
- Raw values represent the measured numeric value multiplied by 1000.

PDH exposes the default scale as metadata but does not automatically apply it
to `PDH_FMT_DOUBLE` (the format used by RTSS). Both 32-bit and 64-bit PDH
consumers were checked locally with the same scaling contract: raw values
`2840` and `1234567` are returned unchanged. The correction formula displays
`2.840` and `1234.567` instead. PDH clients that explicitly set the scale factor
to `-3` should not divide again.

All metrics remain registered, including unavailable ones. Raw 1099511627776
is reserved for unavailable readings; valid raw values are below 2^39. The
correction formula maps the marker to RTSS unavailable. Raw lifetime
statistics can include the marker; use corrected graph/sliding-window
statistics.

The pipeline counters describe sampled dispatch evidence rather than native
Top-Down slots. FE and BE are percentages of cycles; BE is a lower/upper
bound for the monitored token-stall events only, and both bounds require
both source counters. `PMU_pipeline_speculation_ops_pct` retains the raw
dispatched-operation denominator. `PMU_pipeline_flush_slots_pct` and
`PMU_pipeline_undispatched_slots_pct` use six slots per measured cycle;
both require valid dispatched and retired operation counts and cycle capacity.
FE/BE cycle percentages do not form an additive slot stack. The six measured
resource-pressure counters are independent percentages of cycles (overlap is possible), not queue
occupancy. The ROB counter remains unavailable without a validated event.
DRAM demand and HWPF shares use demand, DC HWPF and L2 HWPF DRAM events;
both shares are unavailable if any of the three counters is missing or
the total is zero.

The ignored Windows integration test
`cargo test -p zen2top-platform rtss_singleton_late_start_restart -- --ignored`
requires this registration and an idle publisher. It opens one PDH query
before the provider starts and checks all counters through two complete
start/stop cycles, including unavailable marker transitions.
