//! Visual feedback is derived from the last layout. It never sends a command.
use super::*;
use ratatui::style::Modifier;

pub(super) fn arrows(r: Rect) -> [Rect; 2] {
    if r.width < 8 {
        return [Rect::default(); 2];
    }
    [Rect::new(r.x, r.y, 4, 1), Rect::new(r.x + 4, r.y, 4, 1)]
}
pub(super) fn draw_arrows(state: &AppState, r: Rect, buf: &mut Buffer) {
    if state.workspace != Workspace::Vault || state.tabs.is_empty() {
        return;
    }
    let [back, next] = arrows(r);
    for (rect, caption, enabled) in [
        (back, " ←  ", !state.history.back.is_empty()),
        (next, " →  ", !state.history.forward.is_empty()),
    ] {
        if rect.is_empty() {
            continue;
        }
        let color = if enabled {
            state.theme.accent
        } else {
            state.theme.muted
        };
        Line::from(caption)
            .style(Style::new().fg(color))
            .render(rect, buf);
    }
}
fn hit(config: &Config, state: &AppState, p: Position) -> Option<Rect> {
    let r = &state.regions;
    let row = |a: Rect| Rect::new(a.x, p.y, a.width, 1);
    let list = |a: Rect, offset: usize, len: usize| row_at(a, offset, len, p).map(|_| row(a));
    if state.unsaved_modal.is_visible() {
        return None;
    }
    match state.active_component() {
        ActivePane::Confirm => [state.confirm.confirm_button, state.confirm.cancel_button]
            .into_iter()
            .find(|x| x.contains(p)),
        ActivePane::Picker => state.picker.hit(p).map(|_| row(state.picker.list_area)),
        ActivePane::SearchModal => state.search.row_at(p).map(|_| row(state.search.rows)),
        ActivePane::Splash | ActivePane::VaultSelectorModal => {
            let v = if state.splash_modal.visible {
                &state.splash_modal.vault_selector_state
            } else {
                &state.vault_selector_modal.vault_selector_state
            };
            list(v.rows, v.list_state.offset(), v.items.len())
        }
        ActivePane::ThemeSelectorModal => {
            let v = &state.theme_selector_modal.theme_selector_state;
            list(v.rows, v.list_state.offset(), v.items.len())
        }
        ActivePane::Explorer | ActivePane::NoteEditor | ActivePane::Outline => {
            if let Some(a) = r
                .hints
                .iter()
                .chain(r.shortcuts.iter().map(|v| &v.0))
                .find(|a| a.contains(p))
            {
                return Some(*a);
            }
            if r.header.contains(p) {
                if state.workspace == Workspace::Vault && !state.tabs.is_empty() {
                    let [back, next] = arrows(r.header);
                    if back.contains(p) && !state.history.back.is_empty() {
                        return Some(back);
                    }
                    if next.contains(p) && !state.history.forward.is_empty() {
                        return Some(next);
                    }
                }
                let tab = |x| header::tab_at(r.header, config.symbols.preset, &state.tabs, x);
                let idx = tab(p.x)?;
                let mut x = p.x;
                let mut end = p.x + 1;
                while x > r.header.x && tab(x - 1) == Some(idx) {
                    x -= 1
                }
                while end < r.header.right() && tab(end) == Some(idx) {
                    end += 1
                }
                return Some(Rect::new(x, p.y, end - x, 1));
            }
            if let Some(a) = r.explorer.filter(|a| a.contains(p)) {
                if !state.explorer.is_open() {
                    return Some(a);
                }
                if p.x + 1 == a.right() && state.explorer.visibility == Visibility::Visible {
                    return Some(Rect::new(
                        p.x,
                        state.explorer.list_area.y,
                        1,
                        state.explorer.list_area.height,
                    ));
                }
                return list(
                    state.explorer.list_area,
                    state.explorer.list_state.offset(),
                    state.explorer.flat_items.len(),
                );
            }
            if r.outline.contains(p) {
                if !state.outline.is_open() {
                    return Some(r.outline);
                }
                if p.x == r.outline.x {
                    return Some(Rect::new(p.x, r.outline.y, 1, r.outline.height));
                }
                return list(
                    state.outline.list_area,
                    state.outline.list_state.offset(),
                    state.outline.row_count(),
                );
            }
            if r.note.contains(p) {
                let editor = state.tabs.active_editor()?;
                if !editor.is_editing() && editor.link_at(p.x, p.y).is_some() {
                    return Some(Rect::new(p.x, p.y, 1, 1));
                }
            }
            None
        }
        _ => None,
    }
}
pub(super) fn paint(config: &Config, state: &AppState, buf: &mut Buffer) {
    if let Some(area) = state.mouse.hover.and_then(|p| hit(config, state, p)) {
        buf.set_style(
            area.intersection(buf.area),
            Style::new()
                .fg(state.theme.accent)
                .add_modifier(Modifier::UNDERLINED),
        );
    }
}
