# Windows performance counters for RTSS

## Fixed named-counter mode (experimental)

The original multi-instance provider can leave some RTSS PDH handles bound to
missing instances when zen2top starts after RTSS. The optional singleton
provider has a distinct GUID and object name, `zen2topMetrics`, with one
registered counter per metric and no instance names. Its IDs are append-only.
The original provider and layouts remain supported by `--rtss`.

From an elevated native PowerShell, install the new registration once:

```powershell
.\scripts\rtss\manage.ps1 Install -Singleton
zen2top --rtss-singleton
```

Convert an existing text .ovl layout without overwriting it:

```powershell
.\scripts\rtss\migrate-singleton.ps1 existing.ovl existing-singleton.ovl
```

Load the converted layout once in OverlayEditor. Keep it alongside the
original if the layout references relative image files. For a new source-only
layout, use `zen2top --rtss-singleton --rtss-export-sources singleton-sources.ovl`.
Both approaches retain the existing scaling and unavailable-value formula, and
add an unused `Memory\Available Bytes` source. Do not remove that source: the
RTSS SDK only invalidates unavailable counters when its aggregate PDH query
succeeds, so this system counter prevents stale display on publisher shutdown.
No zen2top service or startup task is needed. The registration metadata stays
installed, but zen2top only supplies values while running.

The Windows registration is independent of the legacy provider:
`typeperf -q zen2topMetrics` should list all 61 named counters even when
zen2top is not running. To remove it, run
`scripts/rtss/manage.ps1 Uninstall -Singleton`.

The ignored Windows integration test
`cargo test -p zen2top-platform rtss_singleton_late_start_restart -- --ignored`
requires this registration and an idle publisher. It opens one PDH query
before the provider starts and checks all counters through two complete
start/stop cycles, including unavailable marker transitions.

Run these commands from the repository root in native 64-bit PowerShell. A
Windows 10/11 SDK with `ctrpp.exe` and `rc.exe`, and Visual Studio C++ Build
Tools, are required. The script discovers the installed tools automatically.

```powershell
# Build and validate the resource DLL without registering anything.
.\scripts\rtss\manage.ps1 Build

# Once, from an elevated PowerShell:
.\scripts\rtss\manage.ps1 Install

# Optional: remove this provider's registration, also elevated.
.\scripts\rtss\manage.ps1 Uninstall
```

The build produces `target/rtss/zen2top-perflib.dll`. Install copies the
manifest and resource-only DLL into `%ProgramFiles%\zen2top\rtss` and
registers the manifest using native `lodctr.exe`. The resource location is
independent of the checkout, so moving the source tree cannot break name
resolution. Updating an already registered manifest requires `Uninstall`
followed by `Install`. Uninstall uses only this provider's GUID and leaves the
resource files in place. Neither action modifies RTSS profiles or layouts.

## OverlayEditor setup

Start `zen2top --rtss` and keep it running. In OverlayEditor, add a Windows
performance counter source, select object `zen2top`, counter `Value`, then
choose a metric's instance by **name** in the source setup. Enable dynamic
mode and use the correction formula `x / (1000 * (x < 1099511627776.0))`. Select the source's display
name, units, and precision as desired.

For bulk source setup, OverlayEditor's **Layouts > Merge** (`Ctrl+M`) accepts
a source-only `.ovl` file. It merges external sources and can leave existing
layers intact when the file contains zero layers and no overlay properties.
For example:

```ini
[General]
Sources=1
Layers=0

[Source0]
Provider=PerfCounter
Name=zen2top IPC
Units=
Format=%.3f
Formula=x / (1000 * (x < 1099511627776.0))
ObjectName=zen2top
InstanceName=PMU_IPC
CounterName=Value
Dynamic=1
```

The source list only configures available data sources; it does not add
visual layers. The user decides whether to merge it and where to display
each source. Use Merge, rather than Import, because Import extracts a packed
overlay container to disk.

## Counter contract and limitations

- Provider GUID: `{D36E1447-DA8D-48F2-94B9-B5E837CF0C81}`
- Counterset GUID: `{8276DC2F-F8B7-4F86-9483-D39CF2D05C51}`
- Counter ID: `1`; type: `PERF_COUNTER_LARGE_RAWCOUNT`; default scale: `-3`
- Counter paths: `\zen2top(<metric_name>)\Value`
- Raw values represent the measured numeric value multiplied by 1000.

PDH exposes the default scale as metadata but does not automatically apply it
to `PDH_FMT_DOUBLE` (the format used by RTSS). Both 32-bit and 64-bit PDH
consumers were checked locally: raw values `2840` and `1234567` are returned
unchanged. The correction formula displays `2.840` and `1234.567` instead.
PDH clients that explicitly set the scale factor to `-3` should not divide
again.

All metrics remain registered, including unavailable ones. Raw 1099511627776 is reserved for unavailable readings; valid raw values are below 2^39. The correction formula maps the marker to RTSS unavailable. Raw lifetime statistics can include the marker; use corrected graph/sliding-window statistics. RTSS's dynamic mode allows queries
for temporarily unavailable instances. RTSS controls the display refresh
and may retain its previous display if its entire Windows performance counter
query fails (for example, when zen2top
stops). Keep at least one continuously available Windows performance counter
source if stale display is a concern. Reopen OverlayEditor if the newly
registered object has not appeared in the source list.

The Windows registration can be checked with `typeperf -q zen2top`. While
zen2top is publishing, `typeperf -qx zen2top` lists live instance paths.
