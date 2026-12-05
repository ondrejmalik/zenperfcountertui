# Example RTSS overlay layouts

Load one of the `.ovl` files through OverlayEditor > Layouts > Load.
Run `zen2top --rtss` and configure the Windows performance counter provider
as described in [the RTSS setup guide](../README.md).

- `zen2top_boxed_overlay.ovl`: compact edge panels.
- `minimal_centered_overlay_side_by_side.ovl`: side-by-side metrics.
- `minimal_centered_overlay_cache_levels.ovl`: cache-level breakdown.

These are user-supplied layouts, preserved byte-for-byte. They may also
require MSI Afterburner hardware sources, the Monocraft Nerd Font, and
machine-specific source selection. Live rendering is not covered by CI.
