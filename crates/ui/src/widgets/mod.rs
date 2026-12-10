//! Small widgets the shell and every page share.
//!
//! These are plain constructors over OpenTUI widgets plus two custom painters
//! (sparkline, gauge). No external chart crate: history and proportion are
//! drawn from block characters.

mod gauge;
mod rule;
mod sparkline;
mod stat;
mod table;

pub use gauge::{Bar, Gauge, bar, gauge};
pub use rule::{page_title, rule};
pub use sparkline::{Sparkline, sparkline};
pub use stat::{StatCard, stat_card};
pub use table::{Cell, Table, compact_table, table};

/// Truncate `text` to at most `width` cells without padding.
pub fn clip(text: &str, width: usize) -> String {
    let length = text.chars().count();
    if width == 0 {
        return String::new();
    }
    if length <= width {
        return text.to_owned();
    }
    let keep = width.saturating_sub(1);
    let mut clipped: String = text.chars().take(keep).collect();
    clipped.push('…');
    clipped
}

/// Truncate or pad `text` to exactly `width` terminal cells.
///
/// Glyphs used by the shell are single-width; this counts Unicode scalars, so
/// a wide character would still be clipped by native drawing.
pub fn fit(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let length = text.chars().count();
    if length >= width {
        return clip(text, width);
    }
    let mut out = String::with_capacity(width * 4);
    out.push_str(text);
    for _ in length..width {
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_never_pads() {
        assert_eq!(clip("abc", 5), "abc");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abcdef", 1), "…");
    }

    #[test]
    fn fit_pads_truncates_and_keeps_the_width() {
        assert_eq!(fit("abc", 5), "abc  ");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abcdef", 1), "…");
        assert_eq!(fit("abc", 0), "");
        assert_eq!(fit("abc", 3), "abc");
    }
}
