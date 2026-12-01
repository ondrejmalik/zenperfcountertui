# Retired: `zen2top` + `rminject` Prototype Integration Plan

> **Status: RETIRED before `v0.3-tui-live` (Issue #60).**
>
> Per `docs/ARCHITECTURE_RULES.md` §4 (`NG-05`) and `GOALS.md` (`AG-08`), DLL injection,
> API hooking, and target process relaunch are permanently out of scope for `zen2top`.
> All allocator inspection in `zen2top` is strictly **external and read-only** via
> `crates/zen2top-platform/src/allocator/` (empirical PE import/export/module inspection,
> VA map classification, and verified exact-build read-only `tier0.dll` inspection).
>
> Do not implement injector commands, relaunch modals, or hot-injection paths in the
> native Rust `v0.3` TUI.
