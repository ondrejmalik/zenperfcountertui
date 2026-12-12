# Example RTSS overlay layouts

Load one of the `.ovl` files through OverlayEditor > Layouts > Load.
Run `zen2top --rtss` (which defaults to the `rtss` preset containing
overlay stall-stack, decode, retiring and pipeline counters; optionally pass `--smooth 1..20`
for counter-weighted rolling smoothing) and configure
the Windows performance counter provider as described in
[the RTSS setup guide](../README.md).

- `zen2top_boxed_overlay.ovl`: edge panels (`116x152` hardware left, `184x190` stalls right).
- `minimal_centered_overlay_side_by_side.ovl`: top-centered (`434x178`) side-by-side hardware and stalls.
- `minimal_centered_overlay_cache_levels.ovl`: top-centered (`232x270`) stacked hardware, stalls, decode and frametime.
- `minimal_centered_overlay_cache_levels_6q.ovl`: stacked variant (`232x321`) with an additional 2x3 independent resource-pressure grid (LQ, ALU, SQ, FP, INT misc, PRF).

All layouts preserve the Opposing Bookends demand stack and separate iTLB/dTLB
readings. The STALLS header shows M (modeled demand CPI, the larger of FETCH +
DATA and TLB + BR) and R (real measured CPI) side by side. Both are in cycles
per retired instruction; the * indicates partial model coverage. The new
independent bars show FE (% cycles), BE* lower/upper bounds for the monitored
subset of backend stalls (% cycles),
SPEC (% ops), and the DRAM demand/HWPF share. Missing values display as --.
The DRAM split requires both DC and L2 prefetch counters; the resource
grid is dispatch pressure, not occupancy or mutually exclusive slots.
Use the `kitchen-sink` preset for both the pipeline and 6Q sources, or
`backend-6q` for focused resource-pressure sampling. Unavailable
sources are expected on narrower presets. The ROB event is not validated
on Zen 2, so the grid shows integer miscellaneous pressure instead.
Reinstall the updated singleton provider before running the new binary.

These user-supplied layouts have been migrated to the
`zen2topMetrics` singleton provider. Their visual layers, source names,
formulas and non-zen2top sources are preserved apart from the updated
stall header and panel dimensions. Keep the unused
`zen2top PDH keepalive` source so RTSS can invalidate stale readings when
zen2top stops. Use `zen2top --rtss --headless` to publish without opening the
TUI.

They may also require MSI Afterburner hardware sources, the Monocraft Nerd
Font, and machine-specific source selection. Live rendering is not covered
by CI.
