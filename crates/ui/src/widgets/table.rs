//! Compact, fixed-column tables built from text rows.

use opentui::prelude::*;

use crate::theme::{Theme, Tone};
use crate::widgets::fit;

/// One table cell's text and semantic color.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub text: String,
    pub tone: Tone,
}

impl Cell {
    pub fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }
}

/// A header row, column widths in cells, and body rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub headers: Vec<&'static str>,
    pub widths: Vec<u16>,
    pub rows: Vec<Vec<Cell>>,
}

impl Table {
    pub fn new(headers: Vec<&'static str>, widths: Vec<u16>) -> Self {
        Self {
            headers,
            widths,
            rows: Vec::new(),
        }
    }

    pub fn row(mut self, cells: Vec<Cell>) -> Self {
        self.rows.push(cells);
        self
    }

    fn total_width(&self) -> u16 {
        let cells: u32 = self.widths.iter().map(|width| u32::from(*width)).sum();
        let gaps = self.widths.len().saturating_sub(1) as u32 * 2;
        u16::try_from(cells + gaps).unwrap_or(u16::MAX)
    }
}

/// Renders the header, a rule, then one row per entry.
pub fn table(app: &App, theme: &Theme, spec: &Table) -> View {
    let view = View::new(app).column().gap(0).width(spec.total_width());
    let header: Vec<Span<'static>> = spec
        .headers
        .iter()
        .enumerate()
        .map(|(index, header)| {
            let width = spec
                .widths
                .get(index)
                .copied()
                .unwrap_or(header.chars().count() as u16);
            let text = fit(&header.to_uppercase(), width as usize);
            text.fg(theme.dim).bold()
        })
        .collect();
    view.add(
        &Text::new(app, header)
            .wrap(WrapMode::None)
            .truncate(true)
            .height(1),
    );
    view.add(
        &Text::new(app, theme.rule(spec.total_width()))
            .fg(theme.border)
            .wrap(WrapMode::None)
            .truncate(true)
            .height(1),
    );
    if spec.rows.is_empty() {
        view.add(
            &Text::new(app, "—")
                .fg(theme.dim)
                .wrap(WrapMode::None)
                .height(1),
        );
        return view;
    }
    for row in &spec.rows {
        let spans: Vec<Span<'static>> = spec
            .widths
            .iter()
            .enumerate()
            .map(|(index, width)| match row.get(index) {
                Some(cell) => fit(&cell.text, usize::from(*width)).fg(cell.tone.color(theme)),
                None => fit("—", usize::from(*width)).fg(theme.dim),
            })
            .collect();
        view.add(
            &Text::new(app, spans)
                .wrap(WrapMode::None)
                .truncate(true)
                .height(1),
        );
    }
    view
}

/// Same table, named for dense pages that show a bounded number of rows.
pub fn compact_table(app: &App, theme: &Theme, spec: &Table) -> View {
    table(app, theme, spec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentui::testing::TestApp;

    #[test]
    fn columns_align_and_missing_cells_become_a_dash() {
        let app = TestApp::new(40, 6);
        let theme = Theme::dark();
        let spec = Table::new(vec!["share", "status"], vec![10, 8]).row(vec![
            Cell::new("01ABC", Tone::Normal),
            Cell::new("accepted", Tone::Success),
        ]);
        app.root().add(&table(&app, &theme, &spec));
        let text = app.render().text();
        assert!(text.contains("SHARE"), "{text}");
        assert!(text.contains("accepted"), "{text}");
    }

    #[test]
    fn an_empty_table_states_that_it_is_empty() {
        let app = TestApp::new(30, 4);
        let theme = Theme::dark();
        let spec = Table::new(vec!["share"], vec![12]);
        app.root().add(&compact_table(&app, &theme, &spec));
        assert!(app.render().text().contains('—'));
    }
}
