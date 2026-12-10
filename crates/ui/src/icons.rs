//! Unicode glyphs that render in default terminal fonts.
//!
//! Geometric shapes, blocks, and arrows only: no Nerd Font private-use area,
//! no emoji presentation, no variation selectors.

/// Brand mark.
pub const LOGO: &str = "◈";

/// Compact two-mark logo for the first-run screen and empty states.
pub const LOGO_ART: [&str; 8] = [
    "   @@@@@@@    @@@@@@@   ",
    "  @@@@@@@@@  @@@@@@@@@  ",
    " @@@@@@@@@@@ @@@@@@@@@@ ",
    "@@@@@@@@@@@@@@@@@@@@@@@@",
    " @@@@@@@@@   @@@@@@@@@@ ",
    "  @@@@@@@     @@@@@@@@  ",
    "     @@         @@@@@   ",
    "                  @     ",
];
/// Dashboard route.
pub const DASHBOARD: &str = "▦";
/// Mining route.
pub const MINING: &str = "◆";
/// Workers route.
pub const WORKERS: &str = "◇";
/// ANN route.
pub const ANN: &str = "▧";
/// Payouts route.
pub const PAYOUTS: &str = "◉";
/// Settings route.
pub const SETTINGS: &str = "◍";

pub const CHECK: &str = "✓";
pub const CROSS: &str = "✕";
pub const WARN: &str = "!";
pub const INFO: &str = "i";
pub const DOT: &str = "·";
pub const BULLET: &str = "•";
pub const PROMPT: &str = "›";
pub const CLOCK: &str = "◷";
pub const ELLIPSIS: &str = "…";
pub const OK: &str = "●";

pub const ARROW_UP: &str = "↑";
pub const ARROW_DOWN: &str = "↓";

/// Full block, the top of a sparkline bar.
pub const SPARK_FULL: &str = "█";
/// Lowest sparkline bar.
pub const SPARK_EMPTY: &str = "▁";
/// Sparkline heights, lowest to highest.
pub const SPARK_BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// One gauge cell, filled and empty.
pub const GAUGE_FULL: &str = "█";
pub const GAUGE_EMPTY: &str = "░";

/// Frames of a working indicator, advanced on the UI timer while a
/// connection is resolving. The shape itself says "in progress"; it never
/// runs when the session is settled.
pub const SPINNER: [&str; 4] = ["◐", "◓", "◑", "◒"];
