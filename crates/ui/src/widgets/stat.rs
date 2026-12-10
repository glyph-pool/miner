//! A bordered metric card: icon, label, value, detail, and optional history.

use opentui::prelude::*;

use crate::theme::{Theme, Tone};
use crate::widgets::{Sparkline, sparkline};

/// One metric at a glance. Leave `spark` empty when the metric has no history
/// yet; the card keeps its height so a row of cards stays aligned.
pub struct StatCard {
    pub icon: &'static str,
    pub label: String,
    pub value: String,
    pub detail: Option<String>,
    pub tone: Tone,
    pub spark: Option<Vec<f64>>,
}

/// Builds a fixed-height card. Call `.width(..)` on the result to divide a row.
pub fn stat_card(app: &App, theme: &Theme, card: &StatCard) -> View {
    let tone = card.tone.color(theme);
    let label = Text::new(
        app,
        vec![
            format!(" {} ", card.icon).fg(tone),
            card.label.clone().fg(theme.dim),
        ],
    )
    .wrap(WrapMode::None)
    .truncate(true)
    .height(1);

    let value = Text::new(
        app,
        match &card.detail {
            Some(detail) => vec![
                card.value.clone().fg(tone).bold(),
                format!("  {detail}").fg(theme.muted),
            ],
            None => vec![card.value.clone().fg(tone).bold()],
        },
    )
    .wrap(WrapMode::None)
    .truncate(true)
    .height(1);

    let history: View = match &card.spark {
        Some(values) if !values.is_empty() => {
            let chart = sparkline(app, theme, Sparkline::new(values.clone(), None, card.tone));
            View::new(app).row().height(1).child(&chart)
        }
        _ => View::new(app).height(1),
    };

    View::new(app)
        .column()
        .height(5)
        .min_width(0.0)
        .shrink(1.0)
        .overflow(Overflow::Hidden)
        .border(BorderStyle::Rounded)
        .border_color(theme.border)
        .padding_x(1)
        .child(&label)
        .child(&value)
        .child(&history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentui::testing::TestApp;

    #[test]
    fn cards_paint_their_label_value_and_history() {
        let app = TestApp::new(30, 8);
        let theme = Theme::dark();
        let card = stat_card(
            &app,
            &theme,
            &StatCard {
                icon: crate::icons::CHECK,
                label: "ACCEPTED".into(),
                value: "12".into(),
                detail: Some("of 14".into()),
                tone: Tone::Success,
                spark: Some(vec![1.0, 3.0, 2.0]),
            },
        );
        app.root().add(&card);
        let text = app.render().text();
        assert!(text.contains("ACCEPTED"), "{text}");
        assert!(text.contains("12"), "{text}");
        assert!(text.contains("of 14"), "{text}");
        assert!(text.contains('▃'), "{text}");
    }

    #[test]
    fn a_card_without_history_still_has_its_height() {
        let app = TestApp::new(24, 8);
        let theme = Theme::dark();
        let card = stat_card(
            &app,
            &theme,
            &StatCard {
                icon: crate::icons::MINING,
                label: "ATTEMPTS".into(),
                value: "0".into(),
                detail: None,
                tone: Tone::Muted,
                spark: None,
            },
        );
        app.root().add(&card);
        app.render();
        assert_eq!(card.rect().height, 5.0);
    }
}
