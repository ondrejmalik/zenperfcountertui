# Example RTSS overlay layouts

Load one of the `.ovl` files through OverlayEditor > Layouts > Load.
Run `zen2top --rtss` (which defaults to the 3-mux `rtss` preset containing all
overlay stall-stack, decode, and retiring counters; optionally pass `--smooth 1..5`
for counter-weighted rolling smoothing) and configure
the Windows performance counter provider as described in
[the RTSS setup guide](../README.md).

- `zen2top_boxed_overlay.ovl`: compact edge panels.
- `minimal_centered_overlay_side_by_side.ovl`: side-by-side metrics.
- `minimal_centered_overlay_cache_levels.ovl`: cache-level breakdown.

These user-supplied layouts have been migrated to the
`zen2topMetrics` singleton provider. Their visual layers, source names,
formulas and non-zen2top sources are preserved. Keep the unused
`zen2top PDH keepalive` source so RTSS can invalidate stale readings when
zen2top stops. Use `zen2top --rtss --headless` to publish without opening the
TUI.

They may also require MSI Afterburner hardware sources, the Monocraft Nerd
Font, and machine-specific source selection. Live rendering is not covered
by CI.
