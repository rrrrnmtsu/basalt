//! Mouse support: maps terminal cells to source offsets through the last
//! rendered layout (viewport scroll, gutter, meta lines and soft wrap).
//!
//! All coordinates are absolute terminal cells, as crossterm reports them.
//! The mapping uses the text area recorded by the last render, so it is only
//! meaningful after the editor has been drawn at least once.

use std::ops::Range;

use ratatui::layout::Position;

use crate::{
    motion::{self, LinkTarget},
    note_editor::{
        ast,
        cursor::virtual_position_to_source_offset,
        state::{NoteEditorState, SelectionMode},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharClass {
    Word,
    Hiragana,
    Katakana,
    Kanji,
    Whitespace,
    Other,
}

/// Japanese has no spaces between words, so a double click selects a run of
/// one script instead: kanji, hiragana and katakana each form their own run.
fn char_class(c: char) -> CharClass {
    match c {
        c if c.is_whitespace() => CharClass::Whitespace,
        '\u{3040}'..='\u{309F}' => CharClass::Hiragana,
        '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}' | '\u{FF66}'..='\u{FF9F}' => {
            CharClass::Katakana
        }
        '\u{3005}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}' => CharClass::Kanji,
        c if c.is_alphanumeric() || c == '_' => CharClass::Word,
        _ => CharClass::Other,
    }
}

/// The run of same-class characters around `offset`. On a line end the run
/// ending there is taken, so a click past the last word still selects it.
pub(crate) fn word_range(content: &str, offset: usize) -> Option<Range<usize>> {
    let offset = offset.min(content.len());
    let at = content[offset..]
        .chars()
        .next()
        .filter(|&c| c != '\n')
        .map(|_| offset)
        .or_else(|| {
            content[..offset]
                .char_indices()
                .next_back()
                .filter(|&(_, c)| c != '\n')
                .map(|(index, _)| index)
        })?;
    let class = char_class(content[at..].chars().next()?);
    let same = |c: char| c != '\n' && char_class(c) == class;

    let start = content[..at]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| same(c))
        .last()
        .map_or(at, |(index, _)| index);
    let end = content[at..]
        .char_indices()
        .find(|&(_, c)| !same(c))
        .map_or(content.len(), |(index, _)| at + index);
    Some(start..end)
}

/// Read view lays text out with its markup hidden, so its offsets count
/// rendered characters from the start of their block rather than source
/// bytes. Map such an offset back through the parsed links to the source
/// range of the link drawn there.
fn read_link_source(nodes: &[ast::Node], offset: usize) -> Option<Range<usize>> {
    nodes.iter().find_map(|node| {
        let start = node.source_range().start;
        node.rich_text()
            .and_then(|text| {
                text.links()
                    .into_iter()
                    .find(|(rendered, _)| {
                        (start + rendered.start..start + rendered.end).contains(&offset)
                    })
                    .map(|(_, source)| source)
            })
            .or_else(|| read_link_source(node.children(), offset))
    })
}

/// The source line around `offset`, with its trailing newline.
fn line_range(content: &str, offset: usize) -> Range<usize> {
    let start = motion::line_start(content, offset);
    let end = content[offset..]
        .find('\n')
        .map_or(content.len(), |index| offset + index + 1);
    start..end
}

impl NoteEditorState<'_> {
    /// Source byte offset under the terminal cell, or `None` when the cell is
    /// outside the text area (border, gutter, other panes).
    pub fn offset_at(&self, col: u16, row: u16) -> Option<usize> {
        self.text_area
            .contains(Position::new(col, row))
            .then(|| self.offset_at_clamped(col, row))
            .flatten()
    }

    /// Like [`Self::offset_at`] but cells above or below the text area map to
    /// the rows just outside the viewport, which is what lets a drag past the
    /// edge scroll the view.
    fn offset_at_clamped(&self, col: u16, row: u16) -> Option<usize> {
        let area = self.text_area;
        let viewport = self.viewport();
        let doc_row = i64::from(viewport.top()) + i64::from(row)
            - i64::from(area.y)
            - self.virtual_document.meta().len() as i64;
        let doc_col = usize::from(col.saturating_sub(area.x)) + usize::from(viewport.left());
        self.offset_at_virtual(doc_row, doc_col)
    }

    /// Rows without source (blank separators, image space) snap to the end of
    /// the nearest content row above, or the start of the one below.
    fn offset_at_virtual(&self, row: i64, col: usize) -> Option<usize> {
        let lines = self.virtual_document.lines();
        let last = lines.len().checked_sub(1)?;
        let (row, col) = match usize::try_from(row) {
            Err(_) => (0, 0),
            Ok(row) if row > last => (last, usize::MAX),
            Ok(row) => (row, col),
        };

        let (row, col) = (0..=row)
            .rev()
            .find(|&index| lines[index].has_content())
            .map(|found| (found, if found == row { col } else { usize::MAX }))
            .or_else(|| {
                (row + 1..=last)
                    .find(|&index| lines[index].has_content())
                    .map(|found| (found, 0))
            })?;

        virtual_position_to_source_offset((row, col), lines)
    }

    /// Source position under the terminal cell as a 0-based `(line, byte
    /// column)` pair. Respects soft wrap, the gutter, scrolling and
    /// double-width characters. Edit view maps exactly; read view hides
    /// markup, so there the column is exact only on lines without inline
    /// markup (it is consistent with where the read cursor lands).
    pub fn hit_test(&self, col: u16, row: u16) -> Option<(usize, usize)> {
        let offset = self.offset_at(col, row)?;
        let content = self.live_content();
        let line_start = motion::line_start(&content, offset);
        let line = content[..line_start].matches('\n').count();
        Some((line, offset - line_start))
    }

    /// Moves the cursor to the clicked cell and drops any selection. The
    /// clicked position becomes the anchor of a following drag. Returns
    /// whether the cell mapped to text.
    pub fn click(&mut self, col: u16, row: u16) -> bool {
        let Some(offset) = self.offset_at(col, row) else {
            return false;
        };
        self.clear_selection();
        self.break_edit_group();
        self.jump_to_offset(offset);
        self.mouse_anchor = Some(self.cursor.source_offset());
        true
    }

    /// Extends a selection from the click anchor to the dragged-to cell (edit
    /// view only). Dragging above or below the text area moves one row past
    /// the edge, scrolling the view.
    pub fn drag_to(&mut self, col: u16, row: u16) -> bool {
        if !self.is_editing() {
            return false;
        }
        let Some(target) = self.offset_at_clamped(col, row) else {
            return false;
        };
        let anchor = self
            .mouse_anchor
            .unwrap_or_else(|| self.cursor.source_offset());
        if !self.is_selecting() {
            self.set_selection(anchor, self.mouse_selection_mode());
        }
        self.break_edit_group();
        self.jump_to_offset(target);
        true
    }

    fn mouse_selection_mode(&self) -> SelectionMode {
        if self.vim_mode() {
            SelectionMode::Char
        } else {
            SelectionMode::Span
        }
    }

    /// Selects the word under the cell (double click, edit view only).
    pub fn select_word_at(&mut self, col: u16, row: u16) -> bool {
        let range = match (self.is_editing(), self.offset_at(col, row)) {
            (true, Some(offset)) => word_range(&self.live_content(), offset),
            _ => None,
        };
        range.is_some_and(|range| self.select_range(range))
    }

    /// Selects the source line under the cell, newline included (triple
    /// click, edit view only).
    pub fn select_line_at(&mut self, col: u16, row: u16) -> bool {
        let range = match (self.is_editing(), self.offset_at(col, row)) {
            (true, Some(offset)) => Some(line_range(&self.live_content(), offset)),
            _ => None,
        };
        range.is_some_and(|range| self.select_range(range))
    }

    fn select_range(&mut self, range: Range<usize>) -> bool {
        if range.is_empty() {
            return false;
        }
        self.break_edit_group();
        self.mouse_anchor = Some(range.start);
        match self.mouse_selection_mode() {
            // Vim's charwise selection includes the character under the
            // cursor, so the cursor rests on the last selected character.
            SelectionMode::Char => {
                let last = self.live_content()[..range.end]
                    .char_indices()
                    .next_back()
                    .map_or(range.start, |(index, _)| index);
                self.set_selection(range.start, SelectionMode::Char);
                self.jump_to_offset(last);
            }
            mode => {
                self.set_selection(range.start, mode);
                self.jump_to_offset(range.end);
            }
        }
        true
    }

    /// Scrolls the view by `delta` rows (negative scrolls up) without moving
    /// the cursor. The next cursor motion brings the cursor back into view.
    pub fn scroll_lines(&mut self, delta: i32) {
        let max_top = self.max_scroll_top();
        let amount = delta.unsigned_abs() as usize;
        if delta >= 0 {
            self.viewport_mut().scroll_down(amount, max_top);
        } else {
            self.viewport_mut().scroll_up(amount);
        }
    }

    /// The wikilink or URL under the cell, in either view. An aliased
    /// wikilink rendered as its alias resolves to the note it points at.
    pub fn link_at(&self, col: u16, row: u16) -> Option<LinkTarget> {
        let offset = self.offset_at(col, row)?;
        let start = match self.is_editing() {
            true => offset,
            false => read_link_source(&self.ast_nodes, offset)?.start,
        };
        motion::link_at(&self.live_content(), start)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ratatui::{buffer::Buffer, layout::Rect, widgets::StatefulWidget};

    use unicode_width::UnicodeWidthStr;

    use super::*;
    use crate::{
        config::Symbols,
        note_editor::{
            editor::NoteEditor,
            state::{EditMode, View},
        },
    };

    fn state(content: &str, view: View) -> NoteEditorState<'static> {
        let mut state =
            NoteEditorState::new(content, "test", Path::new("test.md"), &Symbols::unicode());
        state.set_editor_enabled(true);
        state.set_view(view);
        state
    }

    /// Renders like the app does, at an offset so the mapping cannot get away
    /// with treating terminal coordinates as editor-relative.
    fn render(state: &mut NoteEditorState, width: u16, height: u16) -> Buffer {
        let area = Rect::new(5, 3, width, height);
        let mut buffer = Buffer::empty(Rect::new(0, 0, width + 10, height + 6));
        NoteEditor::default().render(area, &mut buffer, state);
        buffer
    }

    /// Terminal cell where `needle` is drawn, accounting for wide characters
    /// whose second cell is blank.
    fn cell_of(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let area = buffer.area;
        (area.y..area.bottom())
            .find_map(|y| {
                let mut cells: Vec<(u16, &str)> = vec![];
                let mut x = area.x;
                while x < area.right() {
                    let symbol = buffer[(x, y)].symbol();
                    cells.push((x, symbol));
                    x += symbol.width().max(1) as u16;
                }
                let row: String = cells.iter().map(|(_, symbol)| *symbol).collect();
                let at = row.find(needle)?;
                let index = row[..at].chars().count();
                Some((cells[index].0, y))
            })
            .unwrap_or_else(|| panic!("{needle:?} is not rendered"))
    }

    fn line_col(content: &str, needle: &str) -> (usize, usize) {
        let at = content.find(needle).unwrap();
        let line_start = content[..at].rfind('\n').map_or(0, |i| i + 1);
        (content[..at].matches('\n').count(), at - line_start)
    }

    #[test]
    fn hit_test_maps_wrapped_japanese_line_past_the_gutter() {
        let content = "intro\n\n日本語の 文章を 折り返して 表示する 確認です\n";
        let mut state = state(content, View::Edit(EditMode::Source));
        let buffer = render(&mut state, 24, 14);
        let (x, y) = cell_of(&buffer, "確認");
        assert!(state.gutter_width() > 0);
        assert!(
            y > cell_of(&buffer, "日本語").1,
            "the line must wrap for this test to mean anything"
        );

        assert_eq!(state.hit_test(x, y), Some(line_col(content, "確認")));
        assert_eq!(
            state.hit_test(x + 2, y),
            Some(line_col(content, "認")),
            "the next double-width cell is the next character"
        );
    }

    #[test]
    fn hit_test_follows_the_scroll_position() {
        let content: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let mut state = state(&content, View::Read);
        render(&mut state, 30, 8);
        state.scroll_lines(10);
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "line 15");

        assert_eq!(state.hit_test(x, y), Some((15, 0)));
    }

    #[test]
    fn hit_test_is_none_outside_the_text_area() {
        let mut state = state("alpha\n", View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "alpha");

        assert_eq!(state.hit_test(x - 1, y), None, "gutter");
        assert_eq!(state.hit_test(0, 0), None, "outside the pane");
    }

    #[test]
    fn click_moves_the_cursor_and_clears_the_selection() {
        let content = "first line\nsecond line\n";
        let mut state = state(content, View::Edit(EditMode::Source));
        state.set_selection(0, SelectionMode::Span);
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "line\n".trim_end());
        let (x2, y2) = cell_of(&buffer, "second");

        assert!(state.click(x2 + 3, y2));
        assert_eq!(state.cursor.source_offset(), content.find("ond").unwrap());
        assert!(!state.is_selecting());
        assert!(state.click(x, y));
        assert_eq!(state.cursor.source_offset(), content.find("line").unwrap());
    }

    #[test]
    fn click_past_the_line_end_lands_at_the_end_of_that_line() {
        let content = "short\nlonger line\n";
        let mut state = state(content, View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "short");

        state.click(x + 15, y);
        assert_eq!(state.cursor.source_offset(), "short".len());
    }

    #[test]
    fn drag_selects_from_the_click_anchor() {
        let content = "hello world\nnext\n";
        let mut state = state(content, View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "world");

        state.click(x, y);
        render(&mut state, 30, 8);
        assert!(state.drag_to(x + 5, y));
        assert_eq!(state.selected_text().as_deref(), Some("world"));

        let (nx, ny) = cell_of(&render(&mut state, 30, 8), "next");
        state.drag_to(nx + 2, ny);
        assert_eq!(state.selected_text().as_deref(), Some("world\nne"));
    }

    #[test]
    fn drag_below_the_text_area_scrolls_down() {
        let content: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let mut state = state(&content, View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "line 0");
        state.click(x, y);

        let top = state.viewport().top();
        state.drag_to(x, state.text_area.bottom() + 1);
        assert!(state.viewport().top() > top);
        assert!(state.is_selecting());
    }

    #[test]
    fn drag_does_nothing_in_read_view() {
        let mut state = state("hello world\n", View::Read);
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "hello");

        state.click(x, y);
        assert!(!state.drag_to(x + 4, y));
        assert!(!state.is_selecting());
    }

    #[test]
    fn double_click_selects_a_japanese_word_by_script() {
        let content = "今日はいい天気です\n";
        let mut state = state(content, View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "天気");

        assert!(state.select_word_at(x + 2, y));
        assert_eq!(state.selected_text().as_deref(), Some("天気"));
    }

    #[test]
    fn double_click_selects_an_ascii_word() {
        let mut state = state("foo bar_baz qux\n", View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "bar");

        state.select_word_at(x + 4, y);
        assert_eq!(state.selected_text().as_deref(), Some("bar_baz"));
    }

    #[test]
    fn double_click_in_vim_mode_makes_a_visual_selection() {
        let mut state = NoteEditorState::new(
            "foo bar baz\n",
            "test",
            Path::new("test.md"),
            &Symbols::unicode(),
        );
        state.set_vim_mode(true);
        state.set_editor_enabled(true);
        state.set_view(View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "bar");

        state.select_word_at(x, y);
        assert_eq!(state.selection().map(|s| s.mode), Some(SelectionMode::Char));
        assert_eq!(state.selected_text().as_deref(), Some("bar"));
    }

    #[test]
    fn triple_click_selects_the_whole_line() {
        let mut state = state("one\ntwo three\nfour\n", View::Edit(EditMode::Source));
        let buffer = render(&mut state, 30, 8);
        let (x, y) = cell_of(&buffer, "three");

        assert!(state.select_line_at(x, y));
        assert_eq!(state.selected_text().as_deref(), Some("two three\n"));
    }

    #[test]
    fn scroll_lines_moves_the_view_but_not_the_cursor() {
        let content: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let mut state = state(&content, View::Read);
        render(&mut state, 30, 8);
        let cursor = state.cursor.source_offset();
        let top = state.viewport().top();

        state.scroll_lines(6);
        assert_eq!(state.viewport().top(), top + 6);
        state.scroll_lines(-4);
        assert_eq!(state.viewport().top(), top + 2);
        state.scroll_lines(-100);
        assert_eq!(state.viewport().top(), 0);
        assert_eq!(state.cursor.source_offset(), cursor);
    }

    #[test]
    fn link_at_resolves_an_aliased_wikilink_in_read_view() {
        let mut state = state(
            "# Title\n\nSee [[Note A|alias]] or https://x.com now\n",
            View::Read,
        );
        let buffer = render(&mut state, 50, 8);
        let (ax, ay) = cell_of(&buffer, "alias");
        let (ux, uy) = cell_of(&buffer, "x.com");
        let (sx, sy) = cell_of(&buffer, "See");

        assert_eq!(
            state.link_at(ax + 1, ay),
            Some(LinkTarget::Wikilink("Note A".into()))
        );
        assert_eq!(
            state.link_at(ux, uy),
            Some(LinkTarget::Url("https://x.com".into()))
        );
        assert_eq!(state.link_at(sx, sy), None);
    }

    #[test]
    fn word_range_splits_japanese_by_script() {
        let text = "今日はカタカナとabc_1です";
        let range = |needle: &str| {
            let start = text.find(needle).unwrap();
            word_range(text, start)
        };
        let expected = |needle: &str| {
            let start = text.find(needle).unwrap();
            Some(start..start + needle.len())
        };

        assert_eq!(range("今日"), expected("今日"));
        assert_eq!(range("は"), expected("は"));
        assert_eq!(range("カタカナ"), expected("カタカナ"));
        assert_eq!(range("abc_1"), expected("abc_1"));
        assert_eq!(range("です"), expected("です"));
    }

    #[test]
    fn word_range_at_line_end_takes_the_last_word() {
        assert_eq!(word_range("foo bar\nbaz", 7), Some(4..7));
        assert_eq!(word_range("\n", 0), None);
    }

    #[test]
    fn line_range_includes_the_newline() {
        assert_eq!(line_range("ab\ncd\nef", 4), 3..6);
        assert_eq!(line_range("ab\ncd", 4), 3..5);
    }
}
