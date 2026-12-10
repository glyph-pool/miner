//! One dark palette for the whole shell.
//!
//! Colors are explicit RGB values so the miner looks the same in every
//! terminal. The set is deliberately small: text, structure, and state.

use opentui::style::Color;
use opentui::theme::Theme as AppTheme;

/// Semantic color for a value or state label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Normal,
    Muted,
    Dim,
    Accent,
    Success,
    Warning,
    Error,
}

impl Tone {
    /// The palette color for this tone.
    pub fn color(self, theme: &Theme) -> Color {
        match self {
            Self::Normal => theme.fg,
            Self::Muted => theme.muted,
            Self::Dim => theme.dim,
            Self::Accent => theme.accent,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Error => theme.error,
        }
    }
}

/// The shell palette.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Primary text.
    pub fg: Color,
    /// Secondary text: labels, hints, descriptions.
    pub muted: Color,
    /// Tertiary text: separators and inactive detail.
    pub dim: Color,
    /// Rules, borders, and dividers.
    pub border: Color,
    /// Emphasized headings and the brand.
    pub bold: Color,
    /// Brand and live-value highlight.
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    /// Text on an inverse (selected) row.
    pub inverse_fg: Color,
    /// Background of an inverse (selected) row.
    pub inverse_bg: Color,
    pub background: Color,
    /// Raised surfaces: header, footer, sidebar, modal.
    pub surface: Color,
    /// Use ASCII rules instead of box-drawing glyphs.
    pub ascii: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    /// Graphite on near-black: low chroma except for state colors.
    pub const fn dark() -> Self {
        Self {
            fg: Color::hex(0xd8d8d8),
            muted: Color::hex(0x9a9a9a),
            dim: Color::hex(0x6e6e6e),
            border: Color::hex(0x3a444e),
            bold: Color::hex(0xffffff),
            accent: Color::hex(0x68d3a8),
            success: Color::hex(0x7ec699),
            warning: Color::hex(0xf0c674),
            error: Color::hex(0xff6b6b),
            inverse_fg: Color::hex(0x101418),
            inverse_bg: Color::hex(0xd8d8d8),
            background: Color::hex(0x0d1117),
            surface: Color::hex(0x161c22),
            ascii: false,
        }
    }

    /// The rule glyph, honoring [`Self::ascii`].
    pub const fn rule_glyph(&self) -> char {
        if self.ascii { '-' } else { '─' }
    }

    /// A horizontal rule of `width` cells.
    pub fn rule(&self, width: u16) -> String {
        std::iter::repeat_n(self.rule_glyph(), width as usize).collect()
    }

    /// The palette as OpenTUI's default-widget theme, so native widgets
    /// (scroll bars, selections, focus borders) share the shell colors.
    pub fn app_theme(&self) -> AppTheme {
        let mut theme = AppTheme::dark();
        theme.background = self.background;
        theme.surface = self.surface;
        theme.foreground = self.fg;
        theme.muted = self.muted;
        theme.accent = self.accent;
        theme.border = self.border;
        theme.focus = self.accent;
        theme.selection_bg = self.inverse_bg;
        theme.selection_fg = self.inverse_fg;
        theme.highlight_bg = self.surface;
        theme.highlight_fg = self.bold;
        theme.input_bg = self.surface;
        theme.input_focused_bg = self.surface;
        theme.cursor = self.accent;
        theme.track = self.dim;
        theme.thumb = self.muted;
        theme.success = self.success;
        theme.warning = self.warning;
        theme.error = self.error;
        theme
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_the_ascii_switch_and_width() {
        let theme = Theme::dark();
        assert_eq!(theme.rule(3), "───");
        let ascii = Theme {
            ascii: true,
            ..Theme::dark()
        };
        assert_eq!(ascii.rule(2), "--");
        assert_eq!(ascii.rule(0), "");
    }

    #[test]
    fn tones_resolve_to_palette_colors() {
        let theme = Theme::dark();
        assert_eq!(Tone::Error.color(&theme), theme.error);
        assert_eq!(Tone::Accent.color(&theme), theme.accent);
    }
}
