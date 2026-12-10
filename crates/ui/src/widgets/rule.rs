//! Horizontal rules and page headings.

use opentui::prelude::*;

use crate::theme::Theme;
use crate::widgets::clip;

/// A full-width divider in the border color.
pub fn rule(app: &App, theme: &Theme, width: u16) -> Text {
    Text::new(app, theme.rule(width))
        .fg(theme.border)
        .wrap(WrapMode::None)
        .truncate(true)
        .height(1)
}

/// A page heading: bold title on the left, muted context on the right.
pub fn page_title(app: &App, theme: &Theme, width: u16, title: &str, right: &str) -> Text {
    let width = width as usize;
    let left = format!(" {title}");
    let right = clip(right, width.saturating_sub(left.chars().count()));
    let gap = width.saturating_sub(left.chars().count() + right.chars().count());
    Text::new(
        app,
        vec![
            left.fg(theme.bold).bold(),
            " ".repeat(gap).fg(theme.dim),
            right.fg(theme.muted),
        ],
    )
    .wrap(WrapMode::None)
    .truncate(true)
    .height(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentui::testing::TestApp;

    #[test]
    fn a_title_uses_the_exact_content_width() {
        let app = TestApp::new(40, 3);
        let theme = Theme::dark();
        let title = page_title(&app, &theme, 40, "MINING", "job abc");
        app.root().add(&title);
        let row = app.render().row(0);
        assert_eq!(row.chars().count(), 40);
        assert!(row.starts_with(" MINING"));
        assert!(row.ends_with("job abc"));
    }

    #[test]
    fn rules_clip_to_the_requested_width() {
        let app = TestApp::new(10, 2);
        let theme = Theme::dark();
        app.root().add(&rule(&app, &theme, 6));
        assert_eq!(app.render().row(0).trim_end(), "──────");
    }
}
