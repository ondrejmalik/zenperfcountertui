# Example RTSS overlay layouts

Load one of the `.ovl` files through OverlayEditor > Layouts > Load.
Run `zen2top --rtss` (which defaults to the `rtss` preset containing
overlay stall-stack, decode, retiring and pipeline counters; optionally pass `--smooth 1..20`
for counter-weighted rolling smoothing) and configure
the Windows performance counter provider as described in
[the RTSS setup guide](../README.md).

- `zen2top_boxed_overlay.ovl`: edge panels (`116x152` hardware left, `184x194` pipeline right).
- `minimal_centered_overlay_side_by_side.ovl`: top-centered (`434x194`) side-by-side hardware and pipeline.
- `minimal_centered_overlay_cache_levels.ovl`: top-centered (`232x280`) stacked hardware, pipeline, decode and frametime.
- `minimal_centered_overlay_cache_levels_6q.ovl`: stacked variant (`232x332`) with an additional 2x3 independent resource-pressure grid (LQ, INT, SQ, FP, ROB, PRF).

All layouts follow the prototype's layout: real CPI, IPC, retiring and FPS
in the header, STALLS above PRESSURE, a separate slot rail below the pressure
and TLB/BR rails, and two numeric columns for FETCH and DATA. STALLS uses a
shared full-width 0–100% cycle scale. Cyan FE grows from the left; BE* grows
from the right with the lower bound in bright red and upper bound in dark red.
Purple marks the geometric intersection of the opposing ranges; the dimmer
extension uses the BE upper bound. This intersection does not measure actual
simultaneous events. BE* describes only the monitored backend resources.
No stall percentage is normalized by the sum of FE and BE.

The slot rail shows retiring in green and flushed slots in purple, followed
by unused dispatch capacity. A dim green fill marks estimated retiring if
the measured slot budget is unavailable. The raw dispatched-operation
percentage is displayed beside the slot-normalized flush percentage; these
are different denominators. U is the unused dispatch-slot percentage.
Missing values are shown as --, not zero. HELD marks the previous PMU sample;
NO PMU means the publisher reports no available PMU data.

PRESSURE retains the Opposing Bookends model, M (modeled demand CPI, the larger
of FETCH + DATA and TLB + BR), gear and separate TLB/BR rail. L2 contributions
occupy the bottom 58% of the pressure rail with clipped vertical stripes;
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
Reinstall the updated singleton provider before running the new binary.

These user-supplied layouts use the `zen2topMetrics` singleton provider.
Source names, IDs, formulas and non-zen2top sources are preserved; hardware,
decode and frametime layers are retained. Keep the unused
`zen2top PDH keepalive` source so RTSS can invalidate stale readings when
zen2top stops. Use `zen2top --rtss --headless` to publish without opening the
TUI.

They may also require MSI Afterburner hardware sources, the Monocraft Nerd
Font, and machine-specific source selection. Live rendering is not covered
by CI.
