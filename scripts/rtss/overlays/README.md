# Example RTSS overlay layouts

Load one of the `.ovl` files through OverlayEditor > Layouts > Load.
Run `zen2top --rtss` (which defaults to the 3-mux `rtss` preset containing all
overlay stall-stack, decode, and retiring counters; optionally pass `--smooth 1..20`
for counter-weighted rolling smoothing) and configure
the Windows performance counter provider as described in
[the RTSS setup guide](../README.md).

- `zen2top_boxed_overlay.ovl`: compact edge panels (`116x152` hardware left, `184x136` stalls right) featuring the Opposing Bookends stall stack (`FETCH` left, `DATA` right, two-gear `1.0c`/`2.5c` scale with 5s ghost ticks, fused `TLB`/`BR` rail, and 2x2 recessed `%`-only group cards with centered headers).
- `minimal_centered_overlay_side_by_side.ovl`: compact top-centered (`434x124`) side-by-side hardware + Opposing Bookends stall stack with 2x2 recessed `%`-only group cards and centered headers.
- `minimal_centered_overlay_cache_levels.ovl`: sleek top-centered (`232x216`) stacked hardware + Opposing Bookends stall stack + 2x2 recessed `%`-only group cards with centered headers + decode/frametime.

The STALLS header shows `M` (modeled demand CPI, the larger of
FETCH + DATA and TLB + BR) and `R` (real measured CPI) side by side.
Both are in cycles per retired instruction; `--` means unavailable.
The `*` marks partial model coverage. The right-hand gear ceiling
remains `1.0c` or `2.5c` (`!` marks demand above the ceiling;
the bar uses an effective span expanded to fit the demand).

These user-supplied layouts have been migrated to the
`zen2topMetrics` singleton provider. Their visual layers, source names,
formulas and non-zen2top sources are preserved. Keep the unused
`zen2top PDH keepalive` source so RTSS can invalidate stale readings when
zen2top stops. Use `zen2top --rtss --headless` to publish without opening the
TUI.

They may also require MSI Afterburner hardware sources, the Monocraft Nerd
Font, and machine-specific source selection. Live rendering is not covered
by CI.
