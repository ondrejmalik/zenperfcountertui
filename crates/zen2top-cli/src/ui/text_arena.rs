//! Frame-local text storage shared by the tab renderers.

use bumpalo::{collections::String as BumpString, Bump};
use std::cell::RefCell;

const INITIAL_BYTES: usize = 16 * 1024;
const RETAIN_BYTES: usize = 64 * 1024;

thread_local! {
    static TEXT: RefCell<Bump> = RefCell::new(Bump::with_capacity(INITIAL_BYTES));
}

/// Widgets render synchronously, so text may borrow the arena until this call returns.
/// Drop oversized chunks instead of retaining a one-off large viewport indefinitely.
pub(super) fn with_text_arena<R>(render: impl FnOnce(&Bump) -> R) -> R {
    TEXT.with_borrow_mut(|arena| {
        arena.reset();
        let result = render(arena);
        if arena.allocated_bytes() > RETAIN_BYTES {
            *arena = Bump::with_capacity(INITIAL_BYTES);
        }
        result
    })
}

pub(super) fn format<'a>(arena: &'a Bump, args: std::fmt::Arguments<'_>) -> &'a str {
    bumpalo::format!(in arena, "{}", args).into_bump_str()
}

macro_rules! text {
    ($arena:expr, $($arg:tt)*) => {
        $crate::ui::text_arena::format($arena, format_args!($($arg)*))
    };
}
pub(super) use text;

pub(super) fn repeat(arena: &Bump, ch: char, count: usize) -> &str {
    let mut text = BumpString::with_capacity_in(ch.len_utf8() * count, arena);
    for _ in 0..count {
        text.push(ch);
    }
    text.into_bump_str()
}

pub(super) fn rate(arena: &Bump, v: f64) -> &str {
    if !v.is_finite() || v < 0.0 {
        "N/A"
    } else if v >= 1e9 {
        text!(arena, "{:.2}G/s", v / 1e9)
    } else if v >= 1e6 {
        text!(arena, "{:.1}M/s", v / 1e6)
    } else if v >= 1e3 {
        text!(arena, "{:.1}k/s", v / 1e3)
    } else {
        text!(arena, "{v:.0}/s")
    }
}

pub(super) fn mib(arena: &Bump, value: f64) -> &str {
    if !value.is_finite() || value < 0.0 {
        "N/A"
    } else if value >= 1024.0 {
        text!(arena, "{:.2} GiB", value / 1024.0)
    } else {
        text!(arena, "{value:.1} MiB")
    }
}
