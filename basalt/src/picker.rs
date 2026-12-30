//! A list modal shared by the command palette, the quick switcher, the folder
//! picker for moving notes, backlinks and the right-click context menu.
//!
//! Every entry carries the [`AppMessage`] it stands for, so choosing an entry
//! runs exactly what its key binding would.

use std::ops::Range;

use ratatui::{
    buffer::Buffer,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Constraint, Flex, Layout, Position, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, StatefulWidget, Widget},
};
use unicode_width::UnicodeWidthStr;

use crate::{app::Message as AppMessage, config::Theme, input::TextInput, search::fuzzy_rank};

#[derive(Clone, Debug, PartialEq)]
pub struct PickerItem<'a> {
    pub label: String,
    pub detail: String,
    pub key: String,
    body: std::sync::Arc<str>,
    pub message: AppMessage<'a>,
}

impl<'a> PickerItem<'a> {
    pub fn new(label: impl Into<String>, message: AppMessage<'a>) -> Self {
        Self {
            label: label.into(),
            detail: String::new(),
            key: String::new(),
            body: Default::default(),
            message,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Placement {
    #[default]
    Center,
    /// A context menu opens at the pointer instead of the middle of the screen.
    At(Position),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PickerState<'a> {
    pub(crate) cursor: Option<Position>,
    pub visible: bool,
    pub(crate) preview: bool,
    pub(crate) busy: bool,
    title: String,
    filterable: bool,
    placement: Placement,
    empty_text: String,
    query: TextInput,
    items: Vec<PickerItem<'a>>,
    /// Indexes into `items` with the matched character ranges of the label.
    filtered: Vec<(usize, Vec<Range<usize>>)>,
    selected: usize,
    offset: usize,
    pub(crate) area: Rect,
    pub(crate) list_area: Rect,
    pub(crate) preview_area: Rect,
    preview_scroll: usize,
    preview_limit: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Up,
    Down,
    PageUp,
    PageDown,
    Accept,
    Close,
    Char(char),
    Paste(String),
    Left,
    Right,
    Home,
    End,
    Delete,
    Backspace,
    ClearQuery,
    /// Pointer on a list row (0-based within the visible rows); `accept` runs it.
    Pick {
        row: u16,
        accept: bool,
    },
    Scroll(i32),
}

pub struct Spec<'a> {
    pub title: String,
    pub items: Vec<PickerItem<'a>>,
    pub filterable: bool,
    pub placement: Placement,
    pub empty_text: String,
}

impl<'a> PickerState<'a> {
    pub fn open(&mut self, spec: Spec<'a>) {
        *self = Self {
            visible: true,
            title: spec.title,
            filterable: spec.filterable,
            placement: spec.placement,
            empty_text: spec.empty_text,
            items: spec.items,
            ..Self::default()
        };
        self.refilter();
    }

    pub fn close(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn scroll_preview(&mut self, delta: i32) {
        let max = self.preview_limit;
        self.preview_scroll = self
            .preview_scroll
            .saturating_add_signed(delta as isize)
            .min(max);
    }
    pub(crate) fn hit(&self, p: Position) -> Option<usize> {
        if !self.list_area.contains(p) {
            return None;
        }
        let i = self.offset + (p.y - self.list_area.y) as usize;
        (i < self.filtered.len()).then_some(i)
    }
    pub(crate) fn action_at(&self, i: usize) -> Option<AppMessage<'a>> {
        self.filtered
            .get(i)
            .map(|(idx, _)| self.items[*idx].message.clone())
    }
    pub fn is_filterable(&self) -> bool {
        self.filterable
    }

    pub fn query(&self) -> &str {
        self.query.value()
    }

    pub fn visible_items(&self) -> impl Iterator<Item = &PickerItem<'a>> {
        self.filtered.iter().map(|(index, _)| &self.items[*index])
    }

    pub fn selected_item(&self) -> Option<&PickerItem<'a>> {
        self.filtered
            .get(self.selected)
            .map(|(index, _)| &self.items[*index])
    }

    pub(crate) fn body(&mut self, i: usize, text: String) {
        if let Some(item) = self.items.get_mut(i) {
            item.body = text.into();
        }
    }
    pub(crate) fn refresh_body(&mut self) {
        if self.query.value().trim().is_empty() {
            return;
        }
        let old = self.filtered.get(self.selected).map(|x| x.0);
        self.refilter();
        if let Some(i) = old.and_then(|i| self.filtered.iter().position(|x| x.0 == i)) {
            self.selected = i;
            self.keep_selection_visible()
        }
    }
    fn refilter(&mut self) {
        let query = self.query.value().trim();
        self.filtered = if query.is_empty() {
            (0..self.items.len()).map(|index| (index, vec![])).collect()
        } else {
            // The label alone would hide a note found by its folder, and the
            // key alone would hide it by name: match all three as one string.
            let haystacks: Vec<String> = self
                .items
                .iter()
                .map(|item| format!("{} {} {}", item.label, item.detail, item.key))
                .collect();
            let label_len: Vec<usize> = self.items.iter().map(|item| item.label.len()).collect();
            fuzzy_rank(query, &haystacks, |text| text.as_str(), 500)
                .into_iter()
                .map(|(index, ranges)| {
                    let ranges = ranges
                        .into_iter()
                        .filter(|range| range.end <= label_len[index])
                        .collect();
                    (index, ranges)
                })
                .collect()
        };
        if self.preview && !query.is_empty() {
            let mut hits = vec![false; self.items.len()];
            for (i, _) in &self.filtered {
                hits[*i] = true;
            }
            let q = query.to_ascii_lowercase();
            self.filtered
                .sort_by_key(|(i, _)| (!self.items[*i].label.to_lowercase().contains(&q), *i));
            for (i, item) in self.items.iter().enumerate() {
                if !hits[i]
                    && (item.body.contains(query)
                        || (query.bytes().any(|b| b.is_ascii_alphabetic())
                            && item.body.to_ascii_lowercase().contains(&q)))
                {
                    self.filtered.push((i, vec![]))
                }
            }
        }
        self.preview_scroll = 0;
        self.selected = 0;
        self.offset = 0;
    }

    fn page(&self) -> usize {
        usize::from(self.list_area.height.max(1))
    }

    fn move_by(&mut self, delta: isize) {
        let len = self.filtered.len();
        if len == 0 {
            return;
        }
        let next = (self.selected as isize + delta).clamp(0, len as isize - 1);
        self.preview_scroll = 0;
        self.selected = next as usize;
    }

    fn keep_selection_visible(&mut self) {
        let page = self.page();
        if self.selected < self.offset {
            self.offset = self.selected;
        } else if self.selected >= self.offset + page {
            self.offset = self.selected + 1 - page;
        }
    }
}

pub fn update<'a>(message: Message, state: &mut PickerState<'a>) -> Option<AppMessage<'a>> {
    match message {
        Message::Up => state.move_by(-1),
        Message::Down => state.move_by(1),
        Message::PageUp => state.move_by(-(state.page() as isize)),
        Message::PageDown => state.move_by(state.page() as isize),
        Message::Scroll(delta) => {
            let max = state.filtered.len().saturating_sub(state.page());
            state.offset = (state.offset as isize + delta as isize).clamp(0, max as isize) as usize;
            state.selected = state
                .selected
                .clamp(state.offset, state.offset + state.page() - 1);
            state.move_by(0);
            return None;
        }
        Message::Close => state.close(),
        Message::Paste(text) if state.filterable => {
            for c in text.chars().filter(|c| !c.is_control()) {
                state.query.insert_char(c)
            }
            state.refilter();
        }
        Message::Left => state.query.cursor_left(1),
        Message::Right => state.query.cursor_right(1),
        Message::Home => state.query.cursor_line_start(),
        Message::End => state.query.cursor_line_end(),
        Message::Delete => {
            state.query.delete_char_forward();
            state.refilter();
        }
        Message::Char(character) if state.filterable => {
            state.query.insert_char(character);
            state.refilter();
        }
        Message::Backspace if state.filterable => {
            state.query.delete_char();
            state.refilter();
        }
        Message::ClearQuery if state.filterable => {
            state.query.set_value("");
            state.refilter();
        }
        Message::Pick { row, accept } => {
            let index = state.offset + usize::from(row);
            if index >= state.filtered.len() {
                return None;
            }
            state.preview_scroll = 0;
            state.selected = index;
            if accept {
                return update(Message::Accept, state);
            }
        }
        Message::Accept => {
            let message = state.selected_item().map(|item| item.message.clone());
            state.close();
            return message;
        }
        _ => {}
    }
    state.keep_selection_visible();
    None
}

pub fn handle_key_event(key: KeyEvent, filterable: bool) -> Option<Message> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Left if filterable => Some(Message::Left),
        KeyCode::Right if filterable => Some(Message::Right),
        KeyCode::Home if filterable => Some(Message::Home),
        KeyCode::End if filterable => Some(Message::End),
        KeyCode::Delete if filterable => Some(Message::Delete),
        KeyCode::Esc => Some(Message::Close),
        KeyCode::Enter => Some(Message::Accept),
        KeyCode::Up => Some(Message::Up),
        KeyCode::Down => Some(Message::Down),
        KeyCode::PageUp => Some(Message::PageUp),
        KeyCode::PageDown => Some(Message::PageDown),
        KeyCode::Tab => Some(Message::Down),
        KeyCode::BackTab => Some(Message::Up),
        KeyCode::Char('n') if control => Some(Message::Down),
        KeyCode::Char('p') if control => Some(Message::Up),
        KeyCode::Char('u') if control => Some(Message::ClearQuery),
        KeyCode::Char('c') if control => Some(Message::Close),
        // Typed letters belong to the query; without a query box j/k move instead.
        KeyCode::Char('j') if !filterable => Some(Message::Down),
        KeyCode::Char('k') if !filterable => Some(Message::Up),
        KeyCode::Char('q') if !filterable => Some(Message::Close),
        KeyCode::Char(character) if filterable && !control => Some(Message::Char(character)),
        KeyCode::Backspace => Some(Message::Backspace),
        _ => None,
    }
}

pub struct PickerModal<'a> {
    border_type: BorderType,
    theme: Theme,
    _state: std::marker::PhantomData<&'a ()>,
}

impl PickerModal<'_> {
    pub fn new(border_type: BorderType, theme: Theme) -> Self {
        Self {
            border_type,
            theme,
            _state: std::marker::PhantomData,
        }
    }

    fn area(&self, screen: Rect, state: &PickerState) -> Rect {
        let rows = if state.preview {
            22
        } else {
            state.filtered.len().clamp(1, 500) as u16
        };
        let chrome = if state.filterable { 4 } else { 2 };
        match &state.placement {
            Placement::Center => {
                let width =
                    screen
                        .width
                        .saturating_sub(4)
                        .min(if state.preview { 132 } else { 84 });
                let height = (rows + chrome)
                    .min(screen.height.saturating_sub(4) * 7 / 10)
                    .max(chrome + 1);
                let [area] = Layout::vertical([Constraint::Length(height)])
                    .flex(Flex::Center)
                    .areas(screen);
                let [area] = Layout::horizontal([Constraint::Length(width)])
                    .flex(Flex::Center)
                    .areas(area);
                // Sit in the upper part of the screen like a spotlight box, so
                // the list grows downwards as the query loosens.
                Rect {
                    y: screen.y + screen.height / 6,
                    ..area
                }
                .intersection(screen)
            }
            Placement::At(position) => {
                let widest = state
                    .items
                    .iter()
                    .map(|item| item.label.width() + item.key.width() + 6)
                    .max()
                    .unwrap_or(10) as u16;
                let width = widest.max(16).min(screen.width);
                let height = (rows + chrome).min(screen.height);
                let x = position.x.min(screen.right().saturating_sub(width));
                let y = if position.y + height > screen.bottom() {
                    position.y.saturating_sub(height)
                } else {
                    position.y + 1
                };
                Rect::new(x, y, width, height).intersection(screen)
            }
        }
    }
}

fn highlighted<'a>(
    text: &'a str,
    ranges: &[Range<usize>],
    base: Style,
    hit: Style,
) -> Vec<Span<'a>> {
    let mut spans = Vec::new();
    let mut last = 0;
    for range in ranges {
        if range.start < last || range.end > text.len() {
            continue;
        }
        if !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
            continue;
        }
        if range.start > last {
            spans.push(Span::styled(&text[last..range.start], base));
        }
        spans.push(Span::styled(&text[range.clone()], hit));
        last = range.end;
    }
    if last < text.len() {
        spans.push(Span::styled(&text[last..], base));
    }
    spans
}

impl<'a> StatefulWidget for PickerModal<'a> {
    type State = PickerState<'a>;

    fn render(self, screen: Rect, buf: &mut Buffer, state: &mut Self::State) {
        if !state.visible {
            return;
        }
        let area = self.area(screen, state);
        state.area = area;
        Clear.render(area, buf);

        let mut block = Block::bordered()
            .border_type(self.border_type)
            .border_style(Style::new().fg(self.theme.border_active))
            .style(Style::new().fg(self.theme.text).bg(self.theme.background));
        if !state.title.is_empty() {
            block = block.title(Line::from(format!(" {} ", state.title)).bold());
        }
        let count = format!(
            " {}{}/{} ",
            if state.busy { "本文読込中  " } else { "" },
            state.filtered.len(),
            state.items.len()
        );
        if state.preview && area.width >= 58 {
            block = block.title_bottom(
                Line::from(" ↑↓ 選択   Enter 開く   ^N 別タブ ").fg(self.theme.muted),
            );
        }
        if state.filterable {
            block = block.title_bottom(Line::from(count).right_aligned().fg(self.theme.muted));
        }
        let inner = block.inner(area);
        block.render(area, buf);

        let list_area = if state.filterable {
            let [input, rule, list] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Fill(1),
            ])
            .areas(inner);
            let prompt = "› ";
            let query = state.query.value();
            let (display, columns) = state.query.window(input.width.saturating_sub(2) as usize);
            Line::from(vec![
                Span::styled(prompt, Style::new().fg(self.theme.accent)),
                Span::styled(display, Style::new().fg(self.theme.text)),
            ])
            .render(input, buf);
            if query.is_empty() {
                Span::styled("入力して絞り込み", Style::new().fg(self.theme.muted)).render(
                    Rect {
                        x: input.x + 2,
                        ..input
                    },
                    buf,
                );
            }
            // Columns, not chars: a Japanese query would otherwise put the
            // cursor half way through the text.
            let cursor_x = input.x + 2 + columns as u16;
            state.cursor = (cursor_x < input.right()).then_some(Position::new(cursor_x, input.y));
            if cursor_x < input.right() {
                buf.set_style(Rect::new(cursor_x, input.y, 1, 1), Style::new().reversed());
            }
            Block::new()
                .borders(Borders::TOP)
                .border_style(Style::new().fg(self.theme.border))
                .render(rule, buf);
            list
        } else {
            inner
        };
        state.preview_area = Rect::default();
        let list_area = if state.preview && list_area.height >= 6 && list_area.width >= 34 {
            let (list, preview, border) = if list_area.width >= 84 {
                let [l, p] = Layout::horizontal([Constraint::Percentage(45), Constraint::Fill(1)])
                    .areas(list_area);
                (l, p, Borders::LEFT)
            } else {
                let [l, p] = Layout::vertical([Constraint::Percentage(54), Constraint::Fill(1)])
                    .areas(list_area);
                (l, p, Borders::TOP)
            };
            state.preview_area = preview;
            let mut preview_limit = 0;
            if let Some(item) = state.selected_item() {
                use ratatui::widgets::{Paragraph, Wrap};
                let frame = Block::new()
                    .borders(border)
                    .border_style(Style::new().fg(self.theme.border));
                let inner = frame.inner(preview);
                frame.render(preview, buf);
                let q = state.query().trim();
                let needle = q.to_ascii_lowercase();
                let found = if q.is_empty() {
                    None
                } else {
                    item.body
                        .lines()
                        .position(|l| l.to_ascii_lowercase().contains(&needle))
                };
                let mut lines = vec![Line::from(format!(" {}", item.label))
                    .fg(self.theme.accent)
                    .bold()];
                if !item.detail.is_empty() {
                    lines.push(Line::from(format!(" {}", item.detail)).fg(self.theme.muted));
                }
                let first = found.unwrap_or_else(|| {
                    if item.body.starts_with("---\n") || item.body.starts_with("---\r\n") {
                        item.body
                            .lines()
                            .take(60)
                            .enumerate()
                            .skip(1)
                            .find(|(_, l)| l.trim() == "---")
                            .map_or(0, |(i, _)| i + 1)
                    } else {
                        0
                    }
                });
                let height = usize::from(inner.height).saturating_sub(lines.len()).max(1);
                let width = usize::from(inner.width.saturating_sub(1)).max(2);
                let mut rows = Vec::new();
                let needed = state.preview_scroll + height + 12;
                for (i, l) in item
                    .body
                    .lines()
                    .enumerate()
                    .skip(first)
                    .filter(|(_, l)| !l.trim().is_empty())
                {
                    let begin = if Some(i) == found {
                        let at = l.to_ascii_lowercase().find(&needle).unwrap_or(0);
                        l[..at]
                            .char_indices()
                            .rev()
                            .nth(15)
                            .map_or(0, |(idx, _)| idx)
                    } else {
                        0
                    };
                    for part in textwrap::wrap(l[begin..].trim(), width) {
                        let row = Line::from(format!(" {part}"));
                        rows.push(if Some(i) == found {
                            row.fg(self.theme.accent)
                        } else {
                            row.fg(self.theme.text)
                        });
                        if rows.len() >= needed {
                            break;
                        }
                    }
                    if rows.len() >= needed {
                        break;
                    }
                }
                preview_limit = rows.len().saturating_sub(height);
                lines.extend(
                    rows.into_iter()
                        .skip(state.preview_scroll.min(preview_limit))
                        .take(height),
                );
                if item.body.is_empty() {
                    lines.push(
                        Line::from(if state.busy {
                            " 読み込み中…"
                        } else {
                            " 本文プレビューなし"
                        })
                        .fg(self.theme.muted),
                    );
                }
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .render(inner, buf);
            }
            state.preview_limit = preview_limit;
            state.preview_scroll = state.preview_scroll.min(preview_limit);
            list
        } else {
            list_area
        };
        state.list_area = list_area;
        state.keep_selection_visible();

        if state.filtered.is_empty() {
            Span::styled(
                format!(" {}", state.empty_text),
                Style::new().fg(self.theme.muted),
            )
            .render(list_area, buf);
            return;
        }

        let rows = usize::from(list_area.height);
        for (row, (index, ranges)) in state
            .filtered
            .iter()
            .enumerate()
            .skip(state.offset)
            .take(rows)
        {
            let item = &state.items[*index];
            let y = list_area.y + (row - state.offset) as u16;
            let line_area = Rect::new(list_area.x, y, list_area.width, 1);
            let selected = row == state.selected;
            let base = Style::new().fg(self.theme.text);
            let hit = Style::new().fg(self.theme.accent).bold();

            let key_width = item.key.width() as u16;
            let mut spans = vec![Span::raw(if selected { "▌" } else { " " }).fg(self.theme.accent)];
            spans.extend(highlighted(&item.label, ranges, base, hit));
            if !item.detail.is_empty() {
                spans.push(Span::styled(
                    format!("  {}", item.detail),
                    Style::new().fg(self.theme.muted),
                ));
            }
            Line::from(spans).render(
                Rect {
                    width: line_area.width.saturating_sub(key_width + 1),
                    ..line_area
                },
                buf,
            );
            if key_width > 0 && key_width + 2 < line_area.width {
                Span::styled(item.key.as_str(), Style::new().fg(self.theme.muted)).render(
                    Rect::new(line_area.right() - key_width - 1, y, key_width, 1),
                    buf,
                );
            }
            if selected {
                let highlight = Style::new().bg(self.theme.code_bg);
                buf.set_style(
                    line_area,
                    if self.theme.background == ratatui::style::Color::Reset {
                        Style::new().reversed()
                    } else {
                        highlight
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<PickerItem<'static>> {
        vec![
            PickerItem::new("会議メモ", AppMessage::TabNext).detail("work"),
            PickerItem::new("買い物リスト", AppMessage::TabPrevious),
            PickerItem::new("Daily note", AppMessage::CloseTab).key("ctrl+w"),
        ]
    }

    fn open(filterable: bool) -> PickerState<'static> {
        let mut state = PickerState::default();
        state.open(Spec {
            title: "test".into(),
            items: items(),
            filterable,
            placement: Placement::Center,
            empty_text: "none".into(),
        });
        state.list_area = Rect::new(0, 0, 40, 2);
        state
    }

    #[test]
    fn empty_query_lists_every_item_in_original_order() {
        let state = open(true);
        let labels: Vec<_> = state
            .visible_items()
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(labels, ["会議メモ", "買い物リスト", "Daily note"]);
    }

    #[test]
    fn typing_filters_by_label_including_japanese() {
        let mut state = open(true);
        update(Message::Char('買'), &mut state);
        let labels: Vec<_> = state
            .visible_items()
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(labels, ["買い物リスト"]);
    }

    #[test]
    fn query_matches_detail_text_too() {
        let mut state = open(true);
        "work".chars().for_each(|c| {
            update(Message::Char(c), &mut state);
        });
        assert_eq!(state.selected_item().unwrap().label, "会議メモ");
    }

    #[test]
    fn accept_returns_the_selected_items_message_and_closes() {
        let mut state = open(true);
        update(Message::Down, &mut state);
        assert_eq!(
            update(Message::Accept, &mut state),
            Some(AppMessage::TabPrevious)
        );
        assert!(!state.visible);
    }

    #[test]
    fn pick_beyond_the_list_does_nothing() {
        let mut state = open(false);
        state.list_area = Rect::new(0, 0, 40, 10);
        assert_eq!(
            update(
                Message::Pick {
                    row: 7,
                    accept: true
                },
                &mut state
            ),
            None
        );
        assert!(state.visible);
    }

    #[test]
    fn pick_with_accept_runs_the_clicked_entry() {
        let mut state = open(false);
        state.list_area = Rect::new(0, 0, 40, 10);
        assert_eq!(
            update(
                Message::Pick {
                    row: 1,
                    accept: true
                },
                &mut state
            ),
            Some(AppMessage::TabPrevious)
        );
    }

    #[test]
    fn letters_move_the_selection_only_when_there_is_no_query_box() {
        let key = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(handle_key_event(key, false), Some(Message::Down));
        assert_eq!(handle_key_event(key, true), Some(Message::Char('j')));
    }
}
