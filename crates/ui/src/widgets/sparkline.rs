//! Sparkline: a one-row history of a metric drawn with block heights.

use opentui::prelude::*;

use crate::icons;
use crate::theme::{Theme, Tone};

/// A fixed number of samples rendered as block bars, right-aligned so the
/// newest sample sits at the edge.
pub struct Sparkline {
    values: Vec<f64>,
    max: Option<f64>,
    tone: Tone,
    theme: Theme,
}

impl Sparkline {
    /// `max` pins the scale (useful across refreshes); `None` scales to the
    /// largest sample in view.
    pub fn new(values: Vec<f64>, max: Option<f64>, tone: Tone) -> Self {
        Self {
            values,
            max,
            tone,
            theme: Theme::dark(),
        }
    }

    fn bar(&self, value: f64, ceiling: f64) -> char {
        if !value.is_finite() || value <= 0.0 || ceiling <= 0.0 {
            return icons::SPARK_BARS[0];
        }
        let ratio = (value / ceiling).clamp(0.0, 1.0);
        let last = icons::SPARK_BARS.len() - 1;
        icons::SPARK_BARS[(ratio * last as f64).round() as usize]
    }
}

impl Component for Sparkline {
    fn paint(&self, painter: &mut Painter<'_>) {
        let (width, height) = painter.size();
        if width == 0 || height == 0 {
            return;
        }
        if self.values.is_empty() {
            painter.text(0, 0, "—", Style::new().fg(self.theme.dim));
            return;
        }
        let width = width as usize;
        let take = width.min(self.values.len());
        let visible = &self.values[self.values.len() - take..];
        let ceiling = self.max.unwrap_or_else(|| {
            visible
                .iter()
                .copied()
                .filter(|value| value.is_finite())
                .fold(0.0_f64, f64::max)
        });
        let ceiling = if ceiling <= 0.0 { 1.0 } else { ceiling };
        let mut bars = String::with_capacity(take);
        for value in visible {
            bars.push(self.bar(*value, ceiling));
        }
        let color = self.tone.color(&self.theme);
        painter.text((width - take) as i32, 0, &bars, Style::new().fg(color));
    }
}

/// Places a sparkline in the tree, one row high and growing to fill its row.
pub fn sparkline(app: &App, theme: &Theme, mut spec: Sparkline) -> Custom<Sparkline> {
    spec.theme = *theme;
    Custom::new(app, spec).height(1).grow(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentui::testing::TestApp;

    #[test]
    fn bars_track_the_scale_and_keep_the_newest_sample_on_the_right() {
        let app = TestApp::new(6, 2);
        let theme = Theme::dark();
        let chart = sparkline(
            &app,
            &theme,
            Sparkline::new(vec![1.0, 2.0, 4.0], Some(4.0), Tone::Accent),
        );
        app.root().add(&chart);
        let row = app.render().row(0);
        assert_eq!(row.chars().count(), 6);
        assert!(row.starts_with("   ▃▅█"), "right aligned bars: {row:?}");
    }

    #[test]
    fn no_samples_render_an_explicit_absence() {
        let app = TestApp::new(4, 2);
        let theme = Theme::dark();
        app.root().add(&sparkline(
            &app,
            &theme,
            Sparkline::new(Vec::new(), None, Tone::Muted),
        ));
        assert_eq!(app.render().row(0).trim_end(), "—");
    }
}
