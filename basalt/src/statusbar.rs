use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, StatefulWidget, Widget},
};

use unicode_width::UnicodeWidthStr;

use crate::{config::Theme, note_editor::state::Mode};

const STATUSBAR_RIGHT_WIDTH: u16 = 28;

/// Perceived brightness of an RGB colour (0..255). `None` for terminal-default
/// or ANSI colours, whose real value the app can't know.
fn luminance(color: Color) -> Option<f32> {
    match color {
        Color::Rgb(r, g, b) => Some(0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32),
        _ => None,
    }
}

/// The more legible of the theme's background / text over a filled `fill`, so a
/// mode block stays readable whatever colour the mode uses. Falls back to dark
/// text for ANSI/terminal-default themes, whose mode fills are light by default.
fn legible_over(fill: Color, theme: &Theme) -> Color {
    match (
        luminance(fill),
        luminance(theme.background),
        luminance(theme.text),
    ) {
        (Some(fill), Some(background), Some(text)) => {
            if (fill - text).abs() > (fill - background).abs() {
                theme.text
            } else {
                theme.background
            }
        }
        _ => Color::Black,
    }
}

#[derive(Default, Clone, PartialEq)]
pub struct StatusBarState<'a> {
    active_component_name: &'a str,
    mode: Mode,
    word_count: usize,
    char_count: usize,
    /// `(key, label)` pairs, most important first; the tail is dropped when
    /// the bar is too narrow.
    hints: Vec<(String, &'static str)>,
    /// Where each drawn hint landed, index-aligned with `hints`.
    pub hint_areas: Vec<Rect>,
}

impl<'a> StatusBarState<'a> {
    pub fn new(
        active_component_name: &'a str,
        mode: Mode,
        word_count: usize,
        char_count: usize,
    ) -> Self {
        Self {
            active_component_name,
            mode,
            word_count,
            char_count,
            hints: vec![],
            hint_areas: vec![],
        }
    }

    pub fn with_hints(mut self, hints: Vec<(String, &'static str)>) -> Self {
        self.hints = hints;
        self
    }
}

pub struct StatusBar<'a> {
    theme: &'a Theme,
}

impl<'a> StatusBar<'a> {
    pub(crate) fn new(theme: &'a Theme) -> Self {
        Self { theme }
    }
}

impl<'a> StatefulWidget for StatusBar<'a> {
    type State = StatusBarState<'a>;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        let bar = self.theme.status_bar;
        Block::new()
            .style(Style::new().bg(bar.background))
            .render(area, buf);

        let counts = format!("{}字 · {}語 ", state.char_count, state.word_count);
        let counts_width = (counts.width() as u16).min(STATUSBAR_RIGHT_WIDTH);
        let [left, right] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(counts_width),
        ])
        .areas(area);

        let mode = state.mode;
        let mode_color = mode.color(self.theme);
        let mut spans = vec![
            Span::from(format!(" {} ", mode.label()))
                .fg(legible_over(mode_color, self.theme))
                .bg(mode_color)
                .bold(),
            Span::from(format!(" {} ", state.active_component_name))
                .fg(bar.foreground)
                .bold(),
        ];
        let mut x = left.x + spans.iter().map(|span| span.width() as u16).sum::<u16>();

        state.hint_areas.clear();
        for (key, label) in &state.hints {
            let key_text = format!(" {key}");
            let label_text = format!(" {label} ");
            let width = (key_text.width() + label_text.width()) as u16;
            // Never draw half a hint: a clipped hint is a click target whose
            // action the user cannot read.
            if x + width > left.right() {
                break;
            }
            state.hint_areas.push(Rect::new(x, area.y, width, 1));
            spans.push(Span::from(key_text).fg(self.theme.accent).bold());
            spans.push(Span::from(label_text).fg(bar.foreground));
            x += width;
        }
        Line::from(spans).render(left, buf);

        Text::from(counts.fg(bar.foreground))
            .right_aligned()
            .render(right, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legible_over_picks_the_contrasting_neutral() {
        let theme = Theme {
            background: Color::Rgb(20, 20, 20),
            text: Color::Rgb(230, 230, 230),
            ..Theme::default()
        };
        // Light fill -> dark background text; dark fill -> light text.
        assert_eq!(
            legible_over(Color::Rgb(220, 210, 120), &theme),
            theme.background
        );
        assert_eq!(legible_over(Color::Rgb(60, 40, 40), &theme), theme.text);
    }

    #[test]
    fn legible_over_falls_back_to_dark_for_ansi_colours() {
        // Terminal-default themes have no known RGB; their mode fills are light,
        // so dark text stays legible.
        assert_eq!(legible_over(Color::Red, &Theme::default()), Color::Black);
    }
}
