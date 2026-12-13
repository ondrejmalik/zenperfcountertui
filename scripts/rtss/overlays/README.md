# Example RTSS overlay layouts

Load one of the `.ovl` files through OverlayEditor > Layouts > Load.
Keep the accompanying `zen2top-prototype.png` in the same directory: it
contains the shared panel background and native diagonal-hatch sprites.
Run `zen2top --rtss` (which defaults to the `rtss` preset containing
overlay stall-stack, decode, retiring and pipeline counters; optionally pass `--smooth 1..20`
for counter-weighted rolling smoothing) and configure
the Windows performance counter provider as described in
[the RTSS setup guide](../README.md).

- `zen2top_boxed_overlay.ovl`: edge panels (`148x126` hardware left, `220x204` pipeline right).
- `minimal_centered_overlay_side_by_side.ovl`: top-centered (`376x204`) side-by-side hardware and pipeline.
- `minimal_centered_overlay_cache_levels.ovl`: top-centered (`220x352`) stacked hardware, pipeline, decode and frametime.
- `minimal_centered_overlay_cache_levels_6q.ovl`: stacked variant (`220x408`) with an additional 2x3 independent resource-pressure grid (LQ, INT, SQ, FP, ROB, PRF).

All layouts share the compact 220x204 pipeline panel: real CPI and IPC
in the header, FE and BE* labels above the 10px STALLS rail,
FETCH/M/DATA labels above the 15px pressure rail, a 4px TLB/BR rail,
and a separate 4px slot rail with RET, Flush and raw SPEC labels above it.
The sole FPS readout is on the hardware panel. Both panels and the optional
footer use the same rounded, 85%-opaque background and compact typography. Below the divider
are four aligned pairs of colored tier names and right-aligned values,
followed by the labeled 5px DRAM demand/HWPF rail. STALLS uses a
shared full-width 0–100% cycle scale. Cyan FE grows from the left; BE* grows
from the right with the lower bound in bright red and the uncertain
extension in diagonal dark-red hatching.
Purple marks the geometric intersection of the opposing ranges; the dimmer
extension uses the BE upper bound. This intersection does not measure actual
simultaneous events. BE* describes only the monitored backend resources.
No stall percentage is normalized by the sum of FE and BE.

The slot rail shows retiring in green and flushed slots in purple, followed
by unused dispatch capacity. A dim green fill marks estimated retiring if
the measured slot budget is unavailable. The raw dispatched-operation
percentage is displayed beside the slot-normalized flush percentage; these
are different denominators. The undispatched remainder is left empty.
Flush is drawn as a purple dispatched prefix with the exact retiring
prefix drawn over it in muted green (the equivalent of a 70% green fill
over the dark track, precomposited to avoid purple showing through).
Missing values are shown as --, not zero. HELD marks the previous PMU sample;
NO PMU means the publisher reports no available PMU data.

PRESSURE retains the Opposing Bookends model, M (modeled demand CPI, the larger
of FETCH + DATA and TLB + BR), gear and separate TLB/BR rail. L2 contributions
occupy the bottom approximately 58% of the pressure rail with clipped diagonal stripes;
L3/DRAM retain full height. CPI and M are
cycles per retired instruction; the pressure * indicates partial model coverage.
The numeric rows show modeled shares, and the final paired bar shows the DRAM
demand/HWPF share. Missing values display as --.
The DRAM split requires both DC and L2 prefetch counters; the resource
grid is dispatch pressure, not occupancy or mutually exclusive slots.
Use the `rtss` or `kitchen-sink` preset for both the pipeline and 6Q sources, or
`backend-6q` for focused resource-pressure sampling. Unavailable
sources are expected on narrower presets. The ROB value follows the active
family-specific PMU catalog (AF/20 on the validated Matisse host) and represents
retire-token stalls, not occupancy. See the [hardware evidence](../../../docs/benchmarks/dispatch-mask-validation.md).
Upgrade the singleton provider if the installed counter schema predates
the slot-budget counters. The visual reflow itself requires no new counters.

These user-supplied layouts use the `zen2topMetrics` singleton provider.
Existing PMU counter names and IDs, validity handling and non-zen2top
sources are preserved; the hardware, decode and frametime readouts use
the same shared layout style without duplicate IPC or retiring labels.
The reflow replaces obsolete per-stripe formula sources with shared
sprites and native clipping masks. Keep the unused
`zen2top PDH keepalive` source so RTSS can invalidate stale readings when
zen2top stops. Use `zen2top --rtss --headless` to publish without opening the
TUI.

They may also require MSI Afterburner hardware sources, the Monocraft Nerd
Font, and machine-specific source selection. The layout generator
`python scripts/rtss/reflow-prototype.py` is repeatable and the static
geometry/source tests run with `python scripts/test_rtss_overlay_prototype.py`.
CI does not launch a live RTSS renderer.
