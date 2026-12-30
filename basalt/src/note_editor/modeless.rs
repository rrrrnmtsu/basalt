//! The modeless editor used when vim mode is off: GUI-style editing where
//! Shift+motion selects, edits replace the selection and every edit is
//! undoable. Messages it does not own fall through to the shared insert-mode
//! handling in [`super::update_core`].

use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::Size,
};

use crate::{
    app::Message as AppMessage,
    clipboard,
    note_editor::{
        content_update, delete_forward, insert_text, offset, select_at_cursor,
        state::{EditGroup, NoteEditorState, SelectionMode},
        update_core, Message,
    },
};

fn is_motion(message: &Message) -> bool {
    matches!(
        message,
        Message::CursorLeft
            | Message::CursorRight
            | Message::CursorUp
            | Message::CursorDown
            | Message::CursorWordForward
            | Message::CursorWordBackward
            | Message::CursorLineStart
            | Message::CursorLineEnd
            | Message::CursorDocStart
            | Message::CursorDocEnd
            | Message::CursorScreenUp
            | Message::CursorScreenDown
            | Message::PageUp
            | Message::PageDown
    )
}

pub(super) fn update<'a>(
    message: Message,
    size: Size,
    state: &mut NoteEditorState,
) -> Option<AppMessage<'a>> {
    match message {
        Message::KeyEvent(key) => {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let alt = key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                KeyCode::Char(_) if ctrl != alt => {}
                KeyCode::Char(c) => type_char(state, c),
                KeyCode::Enter => type_char(state, '\n'),
                _ => {}
            }
            Some(AppMessage::UpdateSelectedNoteContent((
                state.content.to_string(),
                None,
            )))
        }
        Message::Delete => {
            if delete_selection(state) {
                return Some(content_update(state));
            }
            if offset(state) > 0 {
                state.begin_edit(EditGroup::Deleting);
                state.delete_char();
            }
            None
        }
        Message::DeleteForward => {
            if delete_selection(state) {
                return Some(content_update(state));
            }
            if offset(state) < state.live_content().len() {
                state.begin_edit(EditGroup::Deleting);
                delete_forward(state);
            }
            None
        }
        Message::CutToLineEnd => {
            state.clear_selection();
            state.break_edit_group();
            if offset(state) < state.live_content().len() {
                state.mark_undo_point();
            }
            update_core(message, size, state)
        }
        Message::InsertText(text) => insert_text(state, &text),
        Message::PasteClipboard => {
            let text = clipboard::paste()
                .ok()
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| state.register().text.clone());
            insert_text(state, &text)
        }
        Message::Undo | Message::Redo => {
            state.clear_selection();
            state.break_edit_group();
            let changed = match message {
                Message::Undo => state.undo(),
                _ => state.redo(),
            };
            changed.then(|| content_update(state))
        }
        Message::Copy => {
            let text = state.selected_text()?;
            state.set_register(text.clone(), false);
            Some(AppMessage::CopyToClipboard(text))
        }
        Message::Cut => cut(state),
        Message::SelectAll => {
            state.break_edit_group();
            state.set_selection(0, SelectionMode::Span);
            let end = state.live_content().len();
            state.jump_to_offset(end);
            None
        }
        Message::Select(motion) => {
            state.break_edit_group();
            state.ensure_selection(SelectionMode::Span);
            move_cursor(*motion, size, state)
        }
        message if is_motion(&message) => {
            state.break_edit_group();
            let selection = state.selection_range().filter(|range| !range.is_empty());
            state.clear_selection();
            // Like GUI editors, Left/Right on a selection collapse it to the
            // edge rather than stepping from the cursor.
            match (selection, &message) {
                (Some(range), Message::CursorLeft) => {
                    state.jump_to_offset(range.start);
                    select_at_cursor(state)
                }
                (Some(range), Message::CursorRight) => {
                    state.jump_to_offset(range.end);
                    select_at_cursor(state)
                }
                _ => move_cursor(message, size, state),
            }
        }
        Message::Exit if state.is_selecting() => {
            state.clear_selection();
            None
        }
        message => {
            state.break_edit_group();
            if matches!(
                message,
                Message::Exit | Message::ToggleView | Message::ReadView
            ) {
                state.clear_selection();
            }
            update_core(message, size, state)
        }
    }
}

fn move_cursor<'a>(
    message: Message,
    size: Size,
    state: &mut NoteEditorState,
) -> Option<AppMessage<'a>> {
    match message {
        Message::CursorDocStart => state.jump_to_offset(0),
        Message::CursorDocEnd => {
            let end = state.live_content().len();
            state.jump_to_offset(end);
        }
        Message::PageUp => {
            let page = usize::from(state.viewport().height.max(1));
            state.cursor_up_screen(page);
        }
        Message::PageDown => {
            let page = usize::from(state.viewport().height.max(1));
            state.cursor_down_screen(page);
        }
        message => return update_core(message, size, state),
    }
    select_at_cursor(state)
}

fn type_char(state: &mut NoteEditorState, c: char) {
    let group = EditGroup::Typing {
        after_whitespace: c.is_whitespace(),
    };
    if let Some(range) = state.selection_range().filter(|range| !range.is_empty()) {
        state.clear_selection();
        state.break_edit_group();
        state.splice(range, c.encode_utf8(&mut [0; 4]));
        // The replacement opened its own undo step; keep typing in it.
        state.set_edit_group(Some(group));
        return;
    }
    state.clear_selection();
    if c == '\n' {
        state.break_edit_group();
    }
    state.begin_edit(group);
    state.insert_char(c);
}

/// Deletes a non-empty selection as one undo step. Returns whether it did.
fn delete_selection(state: &mut NoteEditorState) -> bool {
    let range = state.selection_range().filter(|range| !range.is_empty());
    state.clear_selection();
    match range {
        Some(range) => {
            state.break_edit_group();
            state.splice(range, "");
            true
        }
        None => false,
    }
}

/// Cuts the selection, or the whole current line when nothing is selected.
fn cut<'a>(state: &mut NoteEditorState) -> Option<AppMessage<'a>> {
    state.break_edit_group();
    let content = state.live_content();
    let range = state
        .selection_range()
        .filter(|range| !range.is_empty())
        .unwrap_or_else(|| {
            let cursor = offset(state).min(content.len());
            let start = content[..cursor].rfind('\n').map_or(0, |i| i + 1);
            let end = content[cursor..]
                .find('\n')
                .map_or(content.len(), |i| cursor + i + 1);
            start..end
        });
    let text = content.get(range.clone())?.to_string();
    drop(content);
    state.clear_selection();
    if text.is_empty() {
        return None;
    }
    state.set_register(text.clone(), false);
    state.splice(range, "");
    Some(AppMessage::Batch(vec![
        content_update(state),
        AppMessage::CopyToClipboard(text),
    ]))
}
