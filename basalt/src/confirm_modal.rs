//! A yes/no dialog for destructive actions.
//!
//! Only `y` confirms and only `n`/`Esc` cancel. Any other key is ignored rather
//! than read as "cancel", so a stray key press never leaves the user unsure
//! whether they cancelled on purpose.

use ratatui::{
    buffer::Buffer,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Flex, Layout, Position, Rect},
    style::{Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, StatefulWidget, Widget, Wrap},
};
use unicode_width::UnicodeWidthStr;

use crate::{app::Message as AppMessage, config::Theme};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfirmState<'a> {
    pub visible: bool,
    title: String,
    body: String,
    confirm_label: String,
    on_confirm: Option<AppMessage<'a>>,
    pub(crate) area: Rect,
    pub(crate) confirm_button: Rect,
    pub(crate) cancel_button: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Confirm,
    Cancel,
    Click(Position),
}

impl<'a> ConfirmState<'a> {
    pub fn open(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
        confirm_label: impl Into<String>,
        on_confirm: AppMessage<'a>,
    ) {
        *self = Self {
            visible: true,
            title: title.into(),
            body: body.into(),
            confirm_label: confirm_label.into(),
            on_confirm: Some(on_confirm),
            ..Self::default()
        };
    }
}

pub fn update<'a>(message: Message, state: &mut ConfirmState<'a>) -> Option<AppMessage<'a>> {
    match message {
        Message::Confirm => {
            let message = state.on_confirm.take();
            *state = ConfirmState::default();
            message
        }
        Message::Cancel => {
            *state = ConfirmState::default();
            None
        }
        Message::Click(position) => {
            if state.confirm_button.contains(position) {
                update(Message::Confirm, state)
            } else if state.cancel_button.contains(position) || !state.area.contains(position) {
                update(Message::Cancel, state)
            } else {
                None
            }
        }
    }
}

pub fn handle_key_event(key: KeyEvent) -> Option<Message> {
    match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => Some(Message::Confirm),
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => Some(Message::Cancel),
        _ => None,
    }
}

pub struct ConfirmModal<'a> {
    border_type: BorderType,
    theme: Theme,
    _state: std::marker::PhantomData<&'a ()>,
}

impl ConfirmModal<'_> {
    pub fn new(border_type: BorderType, theme: Theme) -> Self {
        Self {
            border_type,
            theme,
            _state: std::marker::PhantomData,
        }
    }
}

impl<'a> StatefulWidget for ConfirmModal<'a> {
    type State = ConfirmState<'a>;

    fn render(self, screen: Rect, buf: &mut Buffer, state: &mut Self::State) {
        if !state.visible {
            return;
        }
        let width = screen.width.saturating_sub(4).min(60);
        let body_lines = (state.body.width() as u16 / width.saturating_sub(4).max(1)) + 1;
        let height = (body_lines + 5).min(screen.height);
        let [area] = Layout::vertical([Constraint::Length(height)])
            .flex(Flex::Center)
            .areas(screen);
        let [area] = Layout::horizontal([Constraint::Length(width)])
            .flex(Flex::Center)
            .areas(area);
        state.area = area;
        Clear.render(area, buf);

        let block = Block::bordered()
            .border_type(self.border_type)
            .border_style(Style::new().fg(self.theme.warning))
            .title(Line::from(format!(" {} ", state.title)).bold())
            .style(Style::new().fg(self.theme.text).bg(self.theme.background));
        let inner = block.inner(area);
        block.render(area, buf);

        let [body, _, buttons] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .horizontal_margin(1)
        .areas(inner);
        Paragraph::new(state.body.as_str())
            .wrap(Wrap { trim: false })
            .render(body, buf);

        let confirm = format!(" y {} ", state.confirm_label);
        let cancel = " n キャンセル ".to_string();
        let [confirm_area, _, cancel_area] = Layout::horizontal([
            Constraint::Length(confirm.width() as u16),
            Constraint::Length(2),
            Constraint::Length(cancel.width() as u16),
        ])
        .flex(Flex::End)
        .areas(buttons);
        state.confirm_button = confirm_area;
        state.cancel_button = cancel_area;
        Span::styled(
            confirm,
            Style::new()
                .fg(self.theme.background)
                .bg(self.theme.error)
                .bold(),
        )
        .render(confirm_area, buf);
        Span::styled(
            cancel,
            Style::new().fg(self.theme.text).bg(self.theme.code_bg),
        )
        .render(cancel_area, buf);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyModifiers;

    use super::*;

    fn opened() -> ConfirmState<'static> {
        let mut state = ConfirmState::default();
        state.open("削除", "消す?", "削除", AppMessage::Quit);
        state
    }

    #[test]
    fn y_runs_the_pending_action_once() {
        let mut state = opened();
        assert_eq!(update(Message::Confirm, &mut state), Some(AppMessage::Quit));
        assert!(!state.visible);
        assert_eq!(update(Message::Confirm, &mut state), None);
    }

    #[test]
    fn unrelated_keys_neither_confirm_nor_cancel() {
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(handle_key_event(key), None);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(handle_key_event(enter), None);
    }

    #[test]
    fn clicking_outside_the_dialog_cancels() {
        let mut state = opened();
        state.area = Rect::new(10, 10, 20, 5);
        assert_eq!(
            update(Message::Click(Position::new(0, 0)), &mut state),
            None
        );
        assert!(!state.visible);
    }

    #[test]
    fn clicking_the_confirm_button_confirms() {
        let mut state = opened();
        state.area = Rect::new(10, 10, 20, 5);
        state.confirm_button = Rect::new(12, 13, 6, 1);
        assert_eq!(
            update(Message::Click(Position::new(13, 13)), &mut state),
            Some(AppMessage::Quit)
        );
    }
}
