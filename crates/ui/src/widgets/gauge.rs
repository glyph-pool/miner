//! One-row gauges and bars.

use opentui::prelude::*;

use crate::icons;
use crate::theme::{Theme, Tone};
use crate::widgets::fit;

/// A labelled, bounded gauge: `label [████░░░░] 50%`.
///
/// A `None` ratio draws an explicitly unknown track instead of guessing.
pub struct Gauge {
    label: String,
    ratio: Option<f64>,
    tone: Tone,
    theme: Theme,
}

impl Gauge {
    pub fn new(label: String, ratio: Option<f64>, tone: Tone) -> Self {
        Self {
            label,
            ratio: ratio.map(|value| value.clamp(0.0, 1.0)),
            tone,
            theme: Theme::dark(),
        }
    }
}

impl Component for Gauge {
    fn paint(&self, painter: &mut Painter<'_>) {
        let (width, height) = painter.size();
        if width == 0 || height == 0 {
            return;
        }
        let width = width as usize;
        let label_width = (width / 2).clamp(4, 22);
        let label = fit(&self.label, label_width);
        let percent = match self.ratio {
            Some(ratio) => format!("{:>3.0}%", ratio * 100.0),
            None => "  —".to_owned(),
        };
        let chrome = 4; // two brackets and two spaces around the track
        let track = width
            .saturating_sub(label.chars().count() + percent.chars().count() + chrome)
            .min(48);
        let color = self.tone.color(&self.theme);
        painter.text(0, 0, &label, Style::new().fg(self.theme.muted));
        if track >= 2 {
            let filled = self
                .ratio
                .map_or(0, |ratio| (ratio * track as f64).round() as usize);
            let x = label.chars().count() + 1;
            painter.text(x as i32, 0, "[", Style::new().fg(self.theme.dim));
            let full: String = std::iter::repeat_n(icons::GAUGE_FULL, filled).collect();
            let empty: String = std::iter::repeat_n(icons::GAUGE_EMPTY, track - filled).collect();
            painter.text((x + 1) as i32, 0, &full, Style::new().fg(color));
            painter.text(
                (x + 1 + filled) as i32,
                0,
                &empty,
                Style::new().fg(self.theme.dim),
            );
            painter.text(
                (x + 1 + track) as i32,
                0,
                "]",
                Style::new().fg(self.theme.dim),
            );
        }
        let percent_x = label.chars().count() + track + chrome - 1;
        painter.text(percent_x as i32, 0, &percent, Style::new().fg(color));
    }
}

/// Places a gauge in the tree.
pub fn gauge(app: &App, theme: &Theme, mut spec: Gauge) -> Custom<Gauge> {
    spec.theme = *theme;
    Custom::new(app, spec)
        .height(1)
        .width(Length::Percent(100.0))
}

/// A bare proportion bar with no label, for table cells and dense headers.
pub struct Bar {
    ratio: f64,
    tone: Tone,
    width: Option<u16>,
    theme: Theme,
}

impl Bar {
    pub fn new(ratio: f64, tone: Tone, width: Option<u16>) -> Self {
        Self {
            ratio: ratio.clamp(0.0, 1.0),
            tone,
            width,
            theme: Theme::dark(),
        }
    }
}

impl Component for Bar {
    fn paint(&self, painter: &mut Painter<'_>) {
        let (width, height) = painter.size();
        if width == 0 || height == 0 {
            return;
        }
        let width = width as usize;
        let filled = (self.ratio * width as f64).round() as usize;
        let full: String = std::iter::repeat_n(icons::GAUGE_FULL, filled).collect();
        let empty: String = std::iter::repeat_n(icons::GAUGE_EMPTY, width - filled).collect();
        painter.text(0, 0, &full, Style::new().fg(self.tone.color(&self.theme)));
        painter.text(filled as i32, 0, &empty, Style::new().fg(self.theme.dim));
    }
}

/// Places a bar in the tree.
pub fn bar(app: &App, theme: &Theme, mut spec: Bar) -> Custom<Bar> {
    let width = spec.width;
    spec.theme = *theme;
    let widget = Custom::new(app, spec).height(1);
    match width {
        Some(width) => widget.width(width),
        None => widget.grow(1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentui::testing::TestApp;

    #[test]
    fn a_gauge_fills_in_proportion_and_reports_percent() {
        let app = TestApp::new(24, 2);
        let theme = Theme::dark();
        app.root().add(&gauge(
            &app,
            &theme,
            Gauge::new("epoch".into(), Some(0.5), Tone::Accent),
        ));
        let row = app.render().row(0);
        assert!(row.contains("50%"), "{row:?}");
        assert!(row.contains('[') && row.contains(']'), "{row:?}");
        assert!(row.contains('█') && row.contains('░'), "{row:?}");
    }

    #[test]
    fn an_unknown_gauge_draws_an_empty_track_and_a_dash() {
        let app = TestApp::new(24, 2);
        let theme = Theme::dark();
        app.root().add(&gauge(
            &app,
            &theme,
            Gauge::new("deadline".into(), None, Tone::Muted),
        ));
        let row = app.render().row(0);
        assert!(row.contains('░'), "{row:?}");
        assert!(!row.contains('█'), "{row:?}");
        assert!(row.trim_end().ends_with('—'), "{row:?}");
    }

    #[test]
    fn a_bar_clamps_out_of_range_ratios() {
        let app = TestApp::new(10, 2);
        let theme = Theme::dark();
        app.root()
            .add(&bar(&app, &theme, Bar::new(9.0, Tone::Success, Some(4))));
        let row = app.render().row(0);
        assert_eq!(row.trim_end(), "████");
    }
}
