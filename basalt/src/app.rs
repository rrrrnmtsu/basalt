#[path = "desk.rs"]
pub mod desk;
#[path = "pointer.rs"]
mod pointer;
use basalt_core::obsidian::{
    self, create_note, create_untitled_dir, create_untitled_note, FindNote, Note, Vault, VaultEntry,
};
use ratatui::{
    buffer::Buffer,
    crossterm::{
        cursor::{MoveTo, SetCursorStyle, Show},
        event::{
            self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
            MouseEventKind,
        },
        execute, terminal,
    },
    layout::{Constraint, Flex, Layout, Position, Rect, Size},
    style::Style,
    text::Line,
    widgets::{Block, Paragraph, StatefulWidget, Widget},
    DefaultTerminal,
};
use ratatui_image::{
    picker::Picker,
    sliced::{SignedPosition, SlicedImage},
};
use tracing::{debug, error, info, warn};

use std::{
    cell::RefCell,
    collections::HashSet,
    fmt::Debug,
    fs,
    io::Result,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    actions, command,
    completion::{self, CompletionState, Dropdown},
    config::{
        self, symbol::Symbols, Config, Keystroke, LineNumbers, NoteEditorMode, TabsSync, Theme,
    },
    confirm_modal::{self, ConfirmModal, ConfirmState},
    debug_log::{self, DebugLogModal, DebugLogModalState, LogLevel},
    explorer::{self, Explorer, ExplorerState, Item, Visibility},
    header,
    header::Header,
    help_modal::{self, HelpModal, HelpModalState},
    image::{ImageKey, ImageStore},
    input::{self, Input, InputModalState},
    note_editor::{
        self, ast,
        editor::NoteEditor,
        state::{EditMode, ImageOverlay, ImageOverlays, Mode, NoteEditorState, View},
    },
    outline::{self, Outline, OutlineState},
    picker::{self, PickerItem, PickerModal, PickerState, Placement, Spec},
    search::{self, SearchModal, SearchState},
    splash_modal::{self, SplashModal, SplashModalState},
    statusbar::{StatusBar, StatusBarState},
    stylized_text::{self, FontStyle},
    tabs::{Tab, TabEditor, Tabs},
    text_counts::{CharCount, WordCount},
    theme_selector_modal::{self, ThemeSelectorModal, ThemeSelectorModalState},
    toast::{self, Toast, TOAST_WIDTH},
    unsaved_modal::{self, PendingAction, UnsavedModal, UnsavedModalState},
    vault_selector_modal::{self, VaultSelectorModal, VaultSelectorModalState},
    vault_watcher::VaultWatcher,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const HELP_TEXT: &str = include_str!("./help.txt");

#[derive(Debug, Default, Clone, PartialEq)]
pub enum ScrollAmount {
    #[default]
    One,
    HalfPage,
}

pub fn calc_scroll_amount(scroll_amount: &ScrollAmount, height: usize) -> usize {
    match scroll_amount {
        ScrollAmount::One => 1,
        ScrollAmount::HalfPage => height / 2,
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum Workspace {
    #[default]
    Vault,
    File,
}

#[derive(Default, Clone)]
pub struct AppState<'a> {
    vault: Vault,
    workspace: Workspace,
    screen_size: Size,
    is_running: bool,
    pending_keys: Vec<Keystroke>,

    active_pane: ActivePane,
    theme: Theme,
    explorer: ExplorerState,
    tabs: Tabs<'a>,
    workspace_dirty: bool,
    autosave_deadline: Option<Instant>,
    pending_tab_hydration: bool,
    opener_failures: command::OpenerFailures,
    outline: OutlineState,
    toasts: Vec<Toast>,

    input_modal: InputModalState,
    splash_modal: SplashModalState<'a>,
    help_modal: HelpModalState,
    search: SearchState,
    completion: CompletionState,
    vault_selector_modal: VaultSelectorModalState<'a>,
    debug_log_modal: DebugLogModalState,
    theme_selector_modal: ThemeSelectorModalState,
    unsaved_modal: UnsavedModalState,

    picker: PickerState<'a>,
    confirm: ConfirmState<'a>,
    regions: Regions,
    history: History,
    desk: desk::Desk,
    worker: Option<desk::Worker>,
    zen: Option<(Visibility, bool, ActivePane)>,
    mouse: MouseTracker,
    pane_widths: config::PaneWidths,
    hints: Vec<actions::Hint<'a>>,
    /// Set by an explicit "open in new tab" request and consumed by the next
    /// SelectNote, which otherwise replaces the active tab.
    open_in_new_tab: bool,
}

/// Where each part of the screen was drawn last frame, for mouse hit-testing.
#[derive(Clone, Debug, Default)]
struct Regions {
    header: Rect,
    content: Rect,
    explorer: Option<Rect>,
    note: Rect,
    outline: Rect,
    hints: Vec<Rect>,
    shortcuts: Vec<(Rect, desk::View)>,
}

/// Notes visited in this session, for back / forward.
#[derive(Clone, Debug, Default)]
struct History {
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    /// Set while back/forward itself opens a note, so that open isn't
    /// recorded as a new visit (which would wipe the forward stack).
    navigating: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    ExplorerEdge,
    OutlineEdge,
    /// Selecting text in the note from the last click.
    Editor,
}

#[derive(Clone, Debug, Default)]
struct MouseTracker {
    hover: Option<Position>,
    overlay_press: Option<(Instant, Position)>,
    tree_click: Option<(Instant, PathBuf)>,
    link: Option<(Position, bool)>,

    last_down: Option<(Instant, Position)>,
    clicks: u8,
    drag: Option<Drag>,
}

fn row_at(rect: Rect, offset: usize, count: usize, p: Position) -> Option<usize> {
    if !rect.contains(p) {
        return None;
    }
    let idx = offset + (p.y - rect.y) as usize;
    (idx < count).then_some(idx)
}
fn wheel_step() -> i32 {
    static STEP: std::sync::OnceLock<i32> = std::sync::OnceLock::new();
    *STEP.get_or_init(|| {
        std::env::var("BASALT_SCROLL_LINES")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|v| (1..=6).contains(v))
            .unwrap_or(1)
    })
}
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

impl MouseTracker {
    /// Counts consecutive clicks at the same cell: 1, 2 (double), 3 (triple).
    fn press(&mut self, position: Position, now: Instant) -> u8 {
        self.clicks = match self.last_down {
            Some((at, last)) if last == position && now.duration_since(at) < DOUBLE_CLICK => {
                (self.clicks % 3) + 1
            }
            _ => 1,
        };
        self.last_down = Some((now, position));
        self.clicks
    }
}

impl<'a> AppState<'a> {
    pub fn vault(&self) -> &Vault {
        &self.vault
    }

    pub fn active_component(&self) -> ActivePane {
        // Ordered top-most first, matching the modal render (z) order so the
        // visually top modal is the one that receives input.
        if self.debug_log_modal.visible {
            return ActivePane::DebugLogModal;
        }

        if self.confirm.visible {
            return ActivePane::Confirm;
        }

        if self.picker.visible {
            return ActivePane::Picker;
        }

        if self.help_modal.visible {
            return ActivePane::HelpModal;
        }

        if self.theme_selector_modal.visible {
            return ActivePane::ThemeSelectorModal;
        }

        if self.search.visible {
            return ActivePane::SearchModal;
        }

        if self.vault_selector_modal.visible {
            return ActivePane::VaultSelectorModal;
        }

        if self.splash_modal.visible {
            return ActivePane::Splash;
        }

        self.active_pane
    }

    pub fn set_running(&self, is_running: bool) -> Self {
        Self {
            is_running,
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message<'a> {
    Quit,
    Exec(String),
    Spawn(String),
    FollowLink(note_editor::LinkTarget),
    CopyToClipboard(String),
    Resize(Size),
    SetActivePane(ActivePane),
    RefreshVault {
        rename: Option<(PathBuf, PathBuf)>,
        select: Option<PathBuf>,
    },
    RescanVault(Vec<VaultEntry>),
    CreateUntitledNote,
    CreateUntitledFolder,
    OpenVault(&'a Vault),
    SelectNote(SelectedNote),
    JumpToLine {
        line: usize,
        column: usize,
    },
    UpdateSelectedNoteContent((String, Option<Vec<ast::Node>>)),
    TabNext,
    TabPrevious,
    CloseTab,

    Batch(Vec<Message<'a>>),
    Toast(toast::Message),
    Input(input::Message),
    Search(search::Message),
    Completion(completion::Message),
    Splash(splash_modal::Message),
    Explorer(explorer::Message),
    NoteEditor(note_editor::Message),
    Outline(outline::Message),
    HelpModal(help_modal::Message),
    VaultSelectorModal(vault_selector_modal::Message),
    DebugLog(debug_log::Message),
    ThemeSelectorModal(theme_selector_modal::Message),
    UnsavedModal(unsaved_modal::Message),
    PreviewTheme(Theme),
    SaveTheme(String),

    OpenPalette,
    OpenSwitcher,
    Desk(desk::View),
    Star,
    MarkUnread,
    Zen,
    OpenBacklinks,
    OpenMovePicker,
    Picker(picker::Message),
    Confirm(confirm_modal::Message),
    RequestDelete,
    DeleteEntry(PathBuf),
    MoveEntry {
        from: PathBuf,
        to_dir: PathBuf,
    },
    NewNotePrompt,
    /// Opens the note at this path and moves focus into it.
    OpenNote(PathBuf),
    /// Runs the message with the next opened note going to a new tab.
    InNewTab(Box<Message<'a>>),
    CloseOtherTabs,
    /// Moves focus to a pane, deactivating the others.
    FocusPane(ActivePane),
    FocusTab(usize),
    HistoryBack,
    HistoryForward,
    CopyNotePath,
    Mouse(MouseEvent),
    Paste(String),
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum ActivePane {
    #[default]
    Splash,
    Explorer,
    NoteEditor,
    Outline,
    Input,
    HelpModal,
    SearchModal,
    VaultSelectorModal,
    DebugLogModal,
    ThemeSelectorModal,
    Picker,
    Confirm,
}

impl From<ActivePane> for &str {
    fn from(value: ActivePane) -> Self {
        match value {
            ActivePane::Splash => "起動",
            ActivePane::Explorer => "ファイル",
            ActivePane::NoteEditor => "ノート",
            ActivePane::Outline => "アウトライン",
            ActivePane::Input => "入力",
            ActivePane::HelpModal => "ヘルプ",
            ActivePane::SearchModal => "全文検索",
            ActivePane::VaultSelectorModal => "Vault選択",
            ActivePane::DebugLogModal => "ログ",
            ActivePane::ThemeSelectorModal => "テーマ",
            ActivePane::Picker => "選択",
            ActivePane::Confirm => "確認",
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SelectedNote {
    name: String,
    path: PathBuf,
    content: String,
}

impl SelectedNote {
    pub fn new(name: &str, path: &Path, content: &str) -> Self {
        Self {
            name: name.to_string(),
            path: path.to_path_buf(),
            content: content.to_string(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn set_name(&mut self, name: &str) {
        self.name = name.to_string();
    }

    pub fn set_path(&mut self, path: &Path) {
        self.path = path.to_path_buf();
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn set_content(&mut self, content: &str) {
        content.clone_into(&mut self.content);
    }
}

impl From<Note> for SelectedNote {
    fn from(value: Note) -> Self {
        Self {
            name: value.name().to_string(),
            path: value.path().to_path_buf(),
            content: fs::read_to_string(value.path()).unwrap_or_default(),
        }
    }
}

impl From<&Note> for SelectedNote {
    fn from(value: &Note) -> Self {
        Self {
            name: value.name().to_string(),
            path: value.path().to_path_buf(),
            content: fs::read_to_string(value.path()).unwrap_or_default(),
        }
    }
}

fn help_text(version: &str) -> String {
    HELP_TEXT.replace("%version-notice", version)
}

/// Applies a colour theme to the app and every sub-state that caches it.
/// The note editor re-lays out so its baked-in span colours update.
fn apply_theme(state: &mut AppState, theme: Theme) {
    state.theme = theme;
    state.explorer.set_theme(&theme);
    state.outline.set_theme(&theme);
    state.tabs.set_theme(&theme);
}

/// Transmits at most one new image per frame. Returns whether one was held back.
fn render_note_images(
    area: Rect,
    buf: &mut Buffer,
    editor: &NoteEditorState,
    store: &mut ImageStore,
) -> bool {
    let ImageOverlays { clip, overlays } = editor.image_overlays(area);
    let mut transmitted = false;
    let mut deferred = false;
    for ImageOverlay {
        key,
        size,
        position,
    } in overlays
    {
        let shown = store.is_shown(&key, size);
        if !shown && transmitted {
            deferred = true;
            render_image_placeholder(clipped_rect(clip, size, position), buf, &key);
            continue;
        }
        match store.protocol_at(&key, size) {
            Some(protocol) => {
                SlicedImage::new(protocol, position).render(clip, buf);
                transmitted |= !shown;
            }
            None => render_image_placeholder(clipped_rect(clip, size, position), buf, &key),
        }
    }
    deferred
}

fn clipped_rect(clip: Rect, size: Size, position: SignedPosition) -> Rect {
    let top = position.y.max(0);
    let bottom = (position.y + size.height as i16).min(clip.height as i16);
    let height = (bottom - top).max(0) as u16;
    Rect {
        x: clip.x + position.x.max(0) as u16,
        y: clip.y + top as u16,
        width: size.width.min(clip.width),
        height,
    }
}

fn render_image_placeholder(area: Rect, buf: &mut Buffer, key: &ImageKey) {
    let label = match key {
        ImageKey::Path(path) => path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("image")
            .to_string(),
        ImageKey::Url(url) => url.clone(),
    };

    Paragraph::new(Line::from(format!("image: {label}")))
        .block(Block::bordered())
        .render(area, buf);
}

fn blit(dst: &mut Buffer, src: &Buffer) {
    dst.area
        .intersection(src.area)
        .positions()
        .for_each(|position| {
            if let (Some(cell), Some(slot)) = (src.cell(position), dst.cell_mut(position)) {
                *slot = cell.clone();
            }
        });
}

fn active_config_section<'a>(
    config: &'a Config,
    active: ActivePane,
) -> &'a config::ConfigSection<'a> {
    match active {
        ActivePane::Splash => &config.splash,
        ActivePane::Explorer => &config.explorer,
        ActivePane::Outline => &config.outline,
        ActivePane::HelpModal => &config.help_modal,
        ActivePane::VaultSelectorModal => &config.vault_selector_modal,
        ActivePane::ThemeSelectorModal => &config.theme_selector_modal,
        ActivePane::Input => &config.input_modal,
        ActivePane::NoteEditor => &config.note_editor,
        ActivePane::SearchModal => &config.search,
        ActivePane::DebugLogModal => &config.debug_log_modal,
        // Both take every key before section lookup; this arm is unreachable
        // in practice and maps to a section without global-looking bindings.
        ActivePane::Picker | ActivePane::Confirm => &config.input_modal,
    }
}

fn focused_cursor(state: &AppState) -> Option<Position> {
    match state.active_component() {
        ActivePane::NoteEditor => state
            .tabs
            .active_editor()
            .and_then(|editor| editor.terminal_cursor),
        ActivePane::Input => state.input_modal.terminal_cursor,
        ActivePane::Picker => state.picker.cursor,
        ActivePane::SearchModal => state.search.terminal_cursor,
        _ => None,
    }
}

fn cursor_style(state: &AppState) -> SetCursorStyle {
    let inserting = match state.active_component() {
        ActivePane::NoteEditor => matches!(
            state.tabs.active_editor().map(NoteEditorState::mode),
            Some(Mode::Insert | Mode::Edit)
        ),
        ActivePane::Input => state.input_modal.is_editing(),
        ActivePane::Picker | ActivePane::SearchModal => true,
        _ => false,
    };
    if inserting {
        SetCursorStyle::SteadyBar
    } else {
        SetCursorStyle::SteadyBlock
    }
}

#[derive(Clone, Copy)]
struct EditorSettings {
    vim_mode: bool,
    line_numbers: LineNumbers,
    experimental_editor: bool,
    wrap: bool,
    default_note_editor_mode: NoteEditorMode,
}

impl From<&Config<'_>> for EditorSettings {
    fn from(config: &Config<'_>) -> Self {
        Self {
            vim_mode: config.vim_mode,
            line_numbers: config.line_numbers,
            experimental_editor: config.experimental_editor,
            wrap: config.wrap,
            default_note_editor_mode: config.default_note_editor_mode,
        }
    }
}

fn build_note_editor<'a>(
    content: &str,
    name: &str,
    path: &Path,
    symbols: &Symbols,
    settings: EditorSettings,
) -> NoteEditorState<'a> {
    let mut editor = NoteEditorState::new(content, name, path, symbols);
    editor.set_vim_mode(settings.vim_mode);
    editor.set_line_numbers(settings.line_numbers);
    editor.set_editor_enabled(settings.experimental_editor);
    editor.set_wrap(settings.wrap);
    // Edit needs the experimental editor; fall back to Read when it is off so
    // the note stays navigable.
    let start_in_edit =
        settings.experimental_editor && settings.default_note_editor_mode == NoteEditorMode::Edit;
    editor.set_view(if start_in_edit {
        View::Edit(EditMode::Source)
    } else {
        View::Read
    });
    editor
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum OpenIn {
    CurrentTab,
    NewTab,
}

fn open_note(state: &mut AppState, config: &Config, selected_note: SelectedNote, open_in: OpenIn) {
    if state.tabs.open_or_focus(selected_note.path()) {
        hydrate_active_tab(state, config);
    } else {
        let editor = build_note_editor(
            &selected_note.content,
            &selected_note.name,
            selected_note.path(),
            &config.symbols,
            EditorSettings::from(config),
        );

        let tab = Tab {
            note: selected_note,
            editor: TabEditor::Loaded(Box::new(editor)),
        };
        // Unsaved edits (autosave off) would be lost by replacing, so they
        // keep their tab and the note opens beside them.
        match open_in {
            OpenIn::CurrentTab if !state.tabs.active_modified() => state.tabs.replace_active(tab),
            _ => state.tabs.open(tab),
        }
    }

    state.workspace_dirty = true;
}

fn record_autosaves(state: &mut AppState, results: impl IntoIterator<Item = Result<PathBuf>>) {
    for error in results.into_iter().filter_map(Result::err) {
        error!(?error, "failed to autosave note");
        state.toasts.push(Toast::error(
            "Failed to autosave note",
            Duration::from_secs(2),
        ));
    }
}

fn leaves_note(state: &AppState, message: &Message) -> bool {
    match message {
        Message::TabNext
        | Message::TabPrevious
        | Message::CloseTab
        | Message::Exec(_)
        | Message::Spawn(_) => true,
        Message::SelectNote(note) => state
            .tabs
            .active_note()
            .is_some_and(|active| active.path() != note.path()),
        Message::SetActivePane(pane) => {
            state.active_pane == ActivePane::NoteEditor && *pane != ActivePane::NoteEditor
        }
        _ => false,
    }
}

fn autosave_on_leave(config: &Config, state: &mut AppState, message: &Message) {
    if !config.autosave {
        return;
    }
    let results = match message {
        Message::OpenVault(_) => state.tabs.autosave_all(),
        message if leaves_note(state, message) => {
            state.tabs.autosave_active().into_iter().collect()
        }
        _ => return,
    };
    record_autosaves(state, results);
}

fn schedule_idle_autosave(config: &Config, state: &mut AppState, now: Instant) {
    if config.autosave {
        state.autosave_deadline = Some(now + config.autosave_delay);
    }
}

fn autosave_when_idle(state: &mut AppState, now: Instant) {
    if state
        .autosave_deadline
        .is_some_and(|deadline| now >= deadline)
    {
        state.autosave_deadline = None;
        let results = state.tabs.autosave_all();
        record_autosaves(state, results);
    }
}

fn hydrate_active_tab(state: &mut AppState, config: &Config) {
    let theme = state.theme;
    let Some(tab) = state.tabs.active_tab_mut() else {
        return;
    };
    if !matches!(tab.editor, TabEditor::Pending) {
        return;
    }

    let content = fs::read_to_string(tab.note.path()).unwrap_or_default();
    tab.note.content.clone_from(&content);
    let mut editor = build_note_editor(
        &content,
        tab.note.name(),
        tab.note.path(),
        &config.symbols,
        EditorSettings::from(config),
    );
    editor.set_theme(&theme);
    tab.editor = TabEditor::Loaded(Box::new(editor));
}

fn seed_tabs_from_workspace(state: &mut AppState, vault: &Vault, entries: &[VaultEntry]) {
    let Some(workspace) = vault.workspace() else {
        return;
    };

    let mut seen = HashSet::new();
    for path in workspace.open_files() {
        let path = vault.path.join(path);
        let Some(note) = entries.find_note(&path) else {
            continue;
        };
        if seen.insert(note.path().to_path_buf()) {
            state
                .tabs
                .open_pending(SelectedNote::new(note.name(), note.path(), ""));
        }
    }

    let active_path = workspace.active_file().map(|path| vault.path.join(path));
    if let Some(active_path) = active_path {
        state.tabs.open_or_focus(&active_path);
    }
    state.pending_tab_hydration = state.tabs.pending_notes().next().is_some();
}

fn save_workspace(state: &AppState) {
    if state.vault.path.as_os_str().is_empty() {
        return;
    }

    let relative = |path: &Path| {
        path.strip_prefix(&state.vault.path)
            .ok()
            .map(Path::to_path_buf)
    };

    let open_files: Vec<PathBuf> = state
        .tabs
        .notes()
        .filter_map(|note| relative(note.path()))
        .collect();
    let open_files: Vec<&Path> = open_files.iter().map(PathBuf::as_path).collect();
    let active_file = state
        .tabs
        .active_note()
        .and_then(|note| relative(note.path()));

    if let Err(error) = state
        .vault
        .save_workspace(&open_files, active_file.as_deref())
    {
        warn!(?error, "failed to save workspace");
    }
}

fn rebuild_outline(state: &mut AppState, config: &Config) {
    let is_open = state.outline.is_open();
    let was_active = state.outline.active;
    state.outline = match state.tabs.active_editor() {
        Some(editor) => OutlineState::new(
            &editor.ast_nodes,
            editor.current_block_idx(),
            is_open,
            &config.symbols,
        ),
        None => OutlineState::new(&[], 0, is_open, &config.symbols),
    };
    state.outline.set_active(was_active);
    // A fresh OutlineState carries the default theme; re-apply the active one so
    // rebuilding (e.g. on a tab switch) doesn't revert it to the default look.
    state.outline.set_theme(&state.theme);
}

fn focus_active_editor(state: &mut AppState) {
    let focused = state.active_pane == ActivePane::NoteEditor;
    if let Some(editor) = state.tabs.active_editor_mut() {
        editor.set_active(focused);
    }
}

fn request_quit(state: &mut AppState) {
    match state.tabs.modified_count() {
        0 => state.is_running = false,
        count => state.unsaved_modal.open(PendingAction::Quit, count),
    }
}

fn request_close_tab(state: &mut AppState, config: &Config) {
    if state.tabs.active_modified() {
        state.unsaved_modal.open(PendingAction::CloseTab, 1);
    } else {
        close_tab(state, config);
    }
}

fn close_tab(state: &mut AppState, config: &Config) {
    state.tabs.close_active();
    hydrate_active_tab(state, config);
    focus_active_editor(state);
    sync_explorer_to_active_tab(state);
    rebuild_outline(state, config);
    state.workspace_dirty = true;
}

fn resolve_unsaved<'a>(
    state: &mut AppState,
    config: &Config,
    message: unsaved_modal::Message,
) -> Option<Message<'a>> {
    let action = state.unsaved_modal.action()?;
    match message {
        unsaved_modal::Message::Cancel => {
            state.unsaved_modal.take();
            return None;
        }
        unsaved_modal::Message::Discard => {}
        unsaved_modal::Message::Save => {
            let saved = match action {
                PendingAction::Quit => state.tabs.save_modified(),
                PendingAction::CloseTab => state.tabs.save_active(),
            };
            if let Err(error) = saved {
                error!(?error, "failed to save before {action:?}");
                return Some(Message::Toast(toast::Message::Create(toast::Toast::error(
                    "Failed to save file",
                    Duration::from_secs(2),
                ))));
            }
        }
    }
    state.unsaved_modal.take();
    match action {
        PendingAction::Quit => state.is_running = false,
        PendingAction::CloseTab => close_tab(state, config),
    }
    None
}

fn sync_explorer_to_active_tab(state: &mut AppState) {
    if let Some(path) = state
        .tabs
        .active_note()
        .map(|note| note.path().to_path_buf())
    {
        state.explorer.reveal_path(&path);
    }
}

/// Raw normal-mode keys that no static binding can express; `None` falls
/// through to the config keybindings.
fn normal_mode_raw_key(
    editor: &note_editor::state::NoteEditorState,
    key: &KeyEvent,
) -> Option<note_editor::Message> {
    let KeyCode::Char(character) = key.code else {
        return None;
    };
    if editor.awaiting_replace() {
        return Some(note_editor::Message::ReplaceTarget(character));
    }
    if editor.awaiting_text_object() {
        return Some(note_editor::Message::TextObjectTarget(character));
    }
    if editor.awaiting_find_target() {
        return Some(note_editor::Message::FindTarget(character));
    }
    match character.to_digit(10) {
        // A lone `0` is the line-start motion; only a count in progress claims it.
        Some(digit) if digit != 0 || editor.has_pending_count() => {
            Some(note_editor::Message::CountDigit(digit as u8))
        }
        _ => None,
    }
}

fn relative_dir(root: &Path, path: &Path) -> String {
    path.parent()
        .and_then(|parent| parent.strip_prefix(root).ok())
        .map(|parent| parent.display().to_string())
        .unwrap_or_default()
}

/// Open tabs first (most recent focus first), then the rest of the vault, so
/// an empty query already offers the notes you were just in.
/// Lines in other notes that link to `name`, as `[[name]]`, `[[name|alias]]`,
/// `[[name#heading]]` or `[[folder/name]]`.
fn backlink_items<'a>(
    notes: &[basalt_core::obsidian::Note],
    name: &str,
    own_path: &Path,
) -> Vec<PickerItem<'a>> {
    let needle = name.to_lowercase();
    let links_here = |line: &str| {
        line.to_lowercase().match_indices("[[").any(|(start, _)| {
            let rest = &line.to_lowercase()[start + 2..];
            let target = rest
                .split(['|', '#', ']'])
                .next()
                .unwrap_or_default()
                .trim();
            let target = target.rsplit('/').next().unwrap_or(target);
            let target = target.strip_suffix(".md").unwrap_or(target);
            target == needle
        })
    };
    notes
        .iter()
        .filter(|note| note.path() != own_path)
        .filter_map(|note| {
            let content = fs::read_to_string(note.path()).ok()?;
            let (line, text) = content
                .lines()
                .enumerate()
                .find(|(_, line)| links_here(line))?;
            Some(
                PickerItem::new(
                    note.name().to_string(),
                    Message::Batch(vec![
                        Message::OpenNote(note.path().to_path_buf()),
                        Message::JumpToLine { line, column: 0 },
                    ]),
                )
                .detail(text.trim().chars().take(80).collect::<String>()),
            )
        })
        .collect()
}

/// Bracketed paste goes to whatever is taking text input; elsewhere it is
/// ignored rather than replayed as key presses that could trigger commands.
fn paste_message<'a>(state: &AppState, text: String) -> Option<Message<'a>> {
    match state.active_component() {
        ActivePane::Picker => Some(Message::Picker(picker::Message::Paste(text))),
        ActivePane::Input => Some(Message::Input(input::Message::Paste(text))),
        ActivePane::SearchModal => Some(Message::Batch(
            text.chars()
                .filter(|character| !character.is_control())
                .map(|character| Message::Search(search::Message::InsertChar(character)))
                .collect(),
        )),
        ActivePane::NoteEditor
            if state
                .tabs
                .active_editor()
                .is_some_and(|editor| editor.is_editing()) =>
        {
            Some(Message::NoteEditor(note_editor::Message::InsertText(text)))
        }
        _ => None,
    }
}

pub struct Startup<'a> {
    pub terminal: DefaultTerminal,
    pub vaults: Vec<&'a Vault>,
    pub initial_vault: Option<Vault>,
    pub initial_file: Option<PathBuf>,
    pub debug: bool,
    pub log_level: LogLevel,
    pub theme_override: Option<String>,
    pub obsidian_config_error: Option<String>,
    pub picker: Picker,
}

#[derive(Clone, PartialEq)]
struct FlushFrame {
    buffer: Buffer,
    cursor: Option<Position>,
    cursor_style: SetCursorStyle,
}

/// Writes frames on its own thread so an image transmit never stalls the main loop.
struct Flusher {
    busy: Arc<AtomicBool>,
    worker: Option<(Sender<FlushFrame>, JoinHandle<()>)>,
}

impl Flusher {
    fn spawn(terminal: Arc<Mutex<DefaultTerminal>>) -> Self {
        let busy = Arc::new(AtomicBool::new(false));
        let (frames, frame_rx) = mpsc::channel::<FlushFrame>();
        let thread_busy = Arc::clone(&busy);
        let handle = thread::spawn(move || {
            let mut last_frame: Option<FlushFrame> = None;
            while let Ok(frame) = frame_rx.recv() {
                if last_frame.as_ref() == Some(&frame) {
                    thread_busy.store(false, Ordering::Release);
                    continue;
                }
                last_frame = Some(frame.clone());
                let FlushFrame {
                    buffer,
                    cursor,
                    cursor_style,
                } = frame;
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let mut terminal = terminal.lock().unwrap_or_else(|poison| poison.into_inner());
                    // Image escapes move the cursor, and ratatui shows it before moving it back.
                    let _ = terminal.hide_cursor();
                    let _ = terminal.draw(|frame| {
                        let target = frame.buffer_mut();
                        if target.area == buffer.area {
                            *target = buffer;
                        } else {
                            blit(target, &buffer);
                        }
                    });
                    if let Some(position) = cursor {
                        let _ = execute!(
                            terminal.backend_mut(),
                            MoveTo(position.x, position.y),
                            cursor_style,
                            Show
                        );
                    }
                }));
                thread_busy.store(false, Ordering::Release);
            }
        });
        Self {
            busy,
            worker: Some((frames, handle)),
        }
    }

    fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    fn send(&self, frame: FlushFrame) {
        if let Some((frames, _)) = &self.worker {
            self.busy.store(true, Ordering::Release);
            if frames.send(frame).is_err() {
                self.busy.store(false, Ordering::Release);
            }
        }
    }
}

impl Drop for Flusher {
    fn drop(&mut self) {
        if let Some((frames, handle)) = self.worker.take() {
            drop(frames);
            let _ = handle.join();
        }
    }
}

struct HydratedTab {
    path: PathBuf,
    content: String,
    editor: NoteEditorState<'static>,
}

pub struct App<'a> {
    state: AppState<'a>,
    config: Config<'a>,
    terminal: Arc<Mutex<DefaultTerminal>>,
    flusher: Flusher,
    images: RefCell<ImageStore>,
    vault_watcher: RefCell<Option<VaultWatcher>>,
    background_hydration: RefCell<Option<Receiver<HydratedTab>>>,
    vault_scan: RefCell<Option<VaultScan>>,
}

/// A vault walk running off the main thread. Only one runs at a time; changes that
/// arrive meanwhile set `dirty`, which starts one more walk once this one lands.
struct VaultScan {
    path: PathBuf,
    rx: Receiver<Vec<VaultEntry>>,
    dirty: bool,
}

impl VaultScan {
    fn spawn(vault: &Vault) -> Self {
        let (tx, rx) = mpsc::channel();
        let scanned = vault.clone();
        thread::spawn(move || {
            let _ = tx.send(scanned.entries());
        });
        Self {
            path: vault.path.clone(),
            rx,
            dirty: false,
        }
    }
}

impl<'a> App<'a> {
    pub fn new(
        state: AppState<'a>,
        config: Config<'a>,
        terminal: DefaultTerminal,
        picker: Picker,
    ) -> Self {
        let terminal = Arc::new(Mutex::new(terminal));
        Self {
            state,
            // TODO: Surface toast if read config returns error
            config,
            flusher: Flusher::spawn(Arc::clone(&terminal)),
            terminal,
            images: RefCell::new(ImageStore::new(picker)),
            vault_watcher: RefCell::new(None),
            background_hydration: RefCell::new(None),
            vault_scan: RefCell::new(None),
        }
    }

    fn ensure_watcher_for(&self, vault: &Vault) {
        let path = vault.path.as_path();
        let mut current = self.vault_watcher.borrow_mut();
        let needs_swap = match current.as_ref() {
            Some(watcher) => watcher.path() != path,
            None => !path.as_os_str().is_empty(),
        };
        if !needs_swap {
            return;
        }
        *current = if path.is_dir() {
            VaultWatcher::new(path, vault.filter()).ok()
        } else {
            None
        };
    }

    fn watcher_has_changes(&self) -> bool {
        self.vault_watcher
            .borrow_mut()
            .as_mut()
            .is_some_and(|w| w.drain())
    }

    fn request_vault_scan(&self, vault: &Vault) {
        let mut scan = self.vault_scan.borrow_mut();
        match scan.as_mut() {
            Some(scan) if scan.path == vault.path => scan.dirty = true,
            _ => *scan = Some(VaultScan::spawn(vault)),
        }
    }

    /// Returns the entries of a finished walk, unless the vault was switched while it ran.
    fn poll_vault_scan(&self, vault: &Vault) -> Option<Vec<VaultEntry>> {
        let mut slot = self.vault_scan.borrow_mut();
        let entries = match slot.as_ref()?.rx.try_recv() {
            Ok(entries) => entries,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                *slot = None;
                return None;
            }
        };

        let scan = slot.take()?;
        if scan.path != vault.path {
            return None;
        }
        if scan.dirty {
            *slot = Some(VaultScan::spawn(vault));
        }
        Some(entries)
    }

    fn ensure_background_hydration(&self, state: &mut AppState<'a>, config: &Config<'a>) {
        if !state.pending_tab_hydration {
            return;
        }
        state.pending_tab_hydration = false;

        let mut pending: Vec<(PathBuf, String)> = state
            .tabs
            .pending_notes()
            .map(|note| (note.path().to_path_buf(), note.name().to_string()))
            .collect();
        if pending.is_empty() {
            return;
        }

        // The active tab is the only one visible right away, so it hydrates first.
        if let Some(active_path) = state.tabs.active_note().map(SelectedNote::path) {
            if let Some(index) = pending.iter().position(|(path, _)| path == active_path) {
                pending.swap(0, index);
            }
        }

        let symbols = config.symbols.clone();
        let settings = EditorSettings::from(config);
        let theme = state.theme;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for (path, name) in pending {
                let content = fs::read_to_string(&path).unwrap_or_default();
                let mut editor = build_note_editor(&content, &name, &path, &symbols, settings);
                editor.set_theme(&theme);
                if tx
                    .send(HydratedTab {
                        path,
                        content,
                        editor,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        *self.background_hydration.borrow_mut() = Some(rx);
    }

    fn apply_background_hydration(&self, state: &mut AppState<'a>) {
        let receiver = self.background_hydration.borrow();
        let Some(rx) = receiver.as_ref() else {
            return;
        };
        while let Ok(hydrated) = rx.try_recv() {
            if let Some(tab) = state.tabs.tab_mut(&hydrated.path) {
                if matches!(tab.editor, TabEditor::Pending) {
                    tab.note.content = hydrated.content;
                    let mut editor = hydrated.editor;
                    // In case the theme changed while this tab was hydrating. A no-op otherwise.
                    editor.set_theme(&state.theme);
                    tab.editor = TabEditor::Loaded(Box::new(editor));
                }
            }
        }
    }

    pub fn start(startup: Startup) -> Result<()> {
        let Startup {
            terminal,
            vaults,
            initial_vault,
            initial_file,
            debug,
            log_level,
            theme_override,
            obsidian_config_error,
            picker,
        } = startup;

        // Off the main thread: compiling every grammar would stall the first layout.
        std::thread::spawn(note_editor::highlight::preload);

        let version = stylized_text::stylize(VERSION, FontStyle::Script);
        let size = terminal.size()?;
        let (mut config, warnings) = config::load().unwrap();

        if let Some(name) = &theme_override {
            config.theme = config::theme::theme_by_name(name);
        }

        let workspace = if initial_file.is_some() {
            Workspace::File
        } else {
            Workspace::Vault
        };
        let show_splash = initial_vault.is_none() && initial_file.is_none();

        let vault = initial_vault.clone().unwrap_or_default();
        let initial_entries = initial_vault.as_ref().map(Vault::entries);
        let explorer = match (&initial_vault, &initial_entries) {
            (Some(v), Some(entries)) => {
                ExplorerState::new(&v.name, entries.clone(), &config.symbols)
            }
            _ => ExplorerState::default(),
        };
        let active_pane = match workspace {
            Workspace::File => ActivePane::NoteEditor,
            Workspace::Vault if initial_vault.is_some() => ActivePane::Explorer,
            Workspace::Vault => ActivePane::default(),
        };

        let mut state = AppState {
            vault,
            workspace,
            explorer,
            active_pane,
            theme: config.theme,
            screen_size: size,
            help_modal: HelpModalState::new(&help_text(&version)),
            vault_selector_modal: VaultSelectorModalState::new(vaults.clone()),
            theme_selector_modal: ThemeSelectorModalState::new(config::theme::load_themes()),
            splash_modal: SplashModalState::new(&version, vaults, show_splash),
            outline: OutlineState {
                symbols: config.symbols.clone(),
                ..Default::default()
            },
            debug_log_modal: DebugLogModalState {
                visible: debug,
                min_level: log_level,
                ..Default::default()
            },
            pane_widths: config::PaneWidths::load(),
            toasts: warnings
                .into_iter()
                .chain(obsidian_config_error)
                .map(|message| {
                    warn!(message, "config warning");
                    toast::Toast::warn(&message, Duration::from_secs(5))
                })
                .collect(),
            ..Default::default()
        };

        if let (Some(vault), Some(entries)) = (&initial_vault, &initial_entries) {
            if config.tabs_sync != TabsSync::Off {
                seed_tabs_from_workspace(&mut state, vault, entries);
            }
            desk::load(&mut state);
            sync_explorer_to_active_tab(&mut state);
            rebuild_outline(&mut state, &config);
        }

        if let Some(path) = initial_file {
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            let content = fs::read_to_string(&path).unwrap_or_default();
            open_note(
                &mut state,
                &config,
                SelectedNote::new(name, &path, &content),
                OpenIn::NewTab,
            );
            if let Some(editor) = state.tabs.active_editor_mut() {
                editor.set_active(true);
            }
            rebuild_outline(&mut state, &config);
        }

        apply_theme(&mut state, config.theme);

        App::new(state, config, terminal, picker).run()
    }

    fn run(&'a mut self) -> Result<()> {
        self.state.is_running = true;

        let mut state = self.state.clone();
        let config = self.config.clone();

        self.ensure_watcher_for(&state.vault);
        self.ensure_background_hydration(&mut state, &config);

        let tick_rate = Duration::from_millis(250);
        let mut last_tick = Instant::now();

        let mut queued = None;
        while state.is_running {
            self.apply_background_hydration(&mut state);
            self.sync_images(&mut state, &config);
            let drew = self.draw(&mut state)?;

            let timeout = if !drew || self.images.borrow().is_busy() {
                Duration::from_millis(16)
            } else {
                tick_rate.saturating_sub(last_tick.elapsed())
            };

            if queued.is_some() || event::poll(timeout)? {
                let mut event = match queued.take() {
                    Some(e) => e,
                    None => event::read()?,
                };
                // Consume bursts before painting. Stop at the first click, drag,
                // resize or key and preserve it for the next frame.
                for _ in 0..31 {
                    if !matches!(
                        event,
                        Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Moved
                                | MouseEventKind::ScrollUp
                                | MouseEventKind::ScrollDown,
                            ..
                        })
                    ) || !event::poll(Duration::ZERO)?
                    {
                        break;
                    }
                    let next = event::read()?;
                    if !matches!(
                        next,
                        Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Moved
                                | MouseEventKind::ScrollUp
                                | MouseEventKind::ScrollDown,
                            ..
                        })
                    ) {
                        queued = Some(next);
                        break;
                    }
                    if !matches!(
                        event,
                        Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Moved,
                            ..
                        })
                    ) {
                        let mut msg = App::handle_event(&config, &mut state, event);
                        while msg.is_some() {
                            msg = App::update(&self.terminal, &config, &mut state, msg);
                        }
                    }
                    event = next;
                }
                let editor_input = matches!(event, Event::Key(_))
                    && state.active_component() == ActivePane::NoteEditor;

                let mut message = App::handle_event(&config, &mut state, event);
                while message.is_some() {
                    message = App::update(&self.terminal, &config, &mut state, message);
                }
                if editor_input {
                    schedule_idle_autosave(&config, &mut state, Instant::now());
                }
                self.ensure_watcher_for(&state.vault);
                self.ensure_background_hydration(&mut state, &config);
            }

            autosave_when_idle(&mut state, Instant::now());

            if let Some(entries) = self.poll_vault_scan(&state.vault) {
                self.images.borrow_mut().forget_failed();
                let mut message = Some(Message::RescanVault(entries));
                while message.is_some() {
                    message = App::update(&self.terminal, &config, &mut state, message);
                }
            }

            if self.watcher_has_changes() {
                self.request_vault_scan(&state.vault);
            }

            for failure in state.opener_failures.drain() {
                App::update(
                    &self.terminal,
                    &config,
                    &mut state,
                    Some(command::opener_failure_toast(&failure)),
                );
            }

            if last_tick.elapsed() >= tick_rate {
                desk::poll(&mut state);
                App::update(
                    &self.terminal,
                    &config,
                    &mut state,
                    Some(Message::Toast(toast::Message::Tick)),
                );
                if state.search.visible {
                    App::update(
                        &self.terminal,
                        &config,
                        &mut state,
                        Some(Message::Search(search::Message::Poll)),
                    );
                }
                if config.tabs_sync == TabsSync::Write && state.workspace_dirty {
                    save_workspace(&state);
                    state.workspace_dirty = false;
                }
                last_tick = Instant::now();
            }
        }

        desk::flush(&mut state);
        if config.tabs_sync == TabsSync::Write {
            save_workspace(&state);
        }

        if config.autosave {
            state
                .tabs
                .autosave_all()
                .into_iter()
                .try_for_each(|result| result.map(drop))?;
        }

        Ok(())
    }

    /// Skips rendering while the flush thread is busy, so a transmit is never dropped.
    fn draw(&self, state: &mut AppState<'a>) -> Result<bool> {
        if self.flusher.is_busy() {
            return Ok(false);
        }

        // A resize race is clipped by `blit`.
        let (width, height) = terminal::size()?;
        let area = Rect::new(0, 0, width, height);
        let mut buffer = Buffer::empty(area);
        self.render(area, &mut buffer, state);

        self.flusher.send(FlushFrame {
            buffer,
            cursor: focused_cursor(state),
            cursor_style: cursor_style(state),
        });

        Ok(true)
    }

    fn sync_images(&self, state: &mut AppState<'a>, config: &Config) {
        let mut store = self.images.borrow_mut();
        store.set_vault(&state.vault);
        store.poll();

        let note_dir = state
            .tabs
            .active_note()
            .and_then(|note| note.path().parent())
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let Some(editor) = state.tabs.active_editor_mut() else {
            return;
        };
        editor.set_image_meta(store.font_size(), config.image_max_height);

        let sources = ast::image_sources(&editor.ast_nodes);
        sources
            .iter()
            .for_each(|source| store.request(source, &note_dir));
        let entries = sources
            .into_iter()
            .map(|source| (source.clone(), store.entry(source, &note_dir)))
            .collect();
        editor.set_image_entries(entries);
        store.retain_sizes(
            editor
                .virtual_document
                .image_placements()
                .iter()
                .map(|placement| (&placement.mark.key, placement.mark.size)),
        );
    }

    fn handle_event(
        config: &'a Config,
        state: &mut AppState<'_>,
        event: Event,
    ) -> Option<Message<'a>> {
        if !matches!(event, Event::Mouse(_)) {
            state.mouse = MouseTracker::default();
        }
        match event {
            Event::Resize(cols, rows) => Some(Message::Resize(Size::new(cols, rows))),
            Event::Key(key_event) if key_event.kind == KeyEventKind::Press => {
                App::handle_key_event(config, state, key_event)
            }
            Event::Mouse(mouse) => Some(Message::Mouse(mouse)),
            Event::Paste(text) => Some(Message::Paste(text)),
            _ => None,
        }
    }

    fn handle_key_event(
        config: &'a Config,
        state: &mut AppState<'_>,
        key_event: KeyEvent,
    ) -> Option<Message<'a>> {
        if state.unsaved_modal.is_visible() {
            state.pending_keys.clear();
            return unsaved_modal::handle_key_event(key_event).map(Message::UnsavedModal);
        }

        if state.confirm.visible {
            state.pending_keys.clear();
            return confirm_modal::handle_key_event(key_event).map(Message::Confirm);
        }

        if state.picker.visible && !state.debug_log_modal.visible {
            state.pending_keys.clear();
            if state.picker.preview
                && key_event.code == KeyCode::Char('n')
                && key_event.modifiers.contains(KeyModifiers::CONTROL)
            {
                let Message::OpenNote(path) = &state.picker.selected_item()?.message else {
                    return None;
                };
                let action = Message::OpenNote(path.clone());
                state.picker.close();
                return Some(Message::InNewTab(Box::new(action)));
            }
            return picker::handle_key_event(key_event, state.picker.is_filterable())
                .map(Message::Picker);
        }

        if state.workspace == Workspace::Vault
            && matches!(
                state.active_component(),
                ActivePane::Explorer | ActivePane::Outline | ActivePane::NoteEditor
            )
            && !state.tabs.active_editor().is_some_and(|e| {
                e.is_editing() && state.active_component() == ActivePane::NoteEditor
            })
        {
            use desk::View;
            let shortcut = match (key_event.modifiers, key_event.code) {
                (KeyModifiers::CONTROL, KeyCode::Char('r')) => Message::Desk(View::Recent),
                (KeyModifiers::CONTROL, KeyCode::Char('g')) => Message::Star,
                (KeyModifiers::CONTROL, KeyCode::Char('t')) => Message::Desk(View::Tabs),
                (KeyModifiers::CONTROL, KeyCode::Char('j')) => Message::Desk(View::Unread),
                (KeyModifiers::NONE, KeyCode::F(2)) => Message::Desk(View::Stars),
                (KeyModifiers::NONE, KeyCode::F(3)) => Message::Desk(View::Projects),
                (KeyModifiers::NONE, KeyCode::F(4)) => Message::Desk(View::Inbox),
                (KeyModifiers::NONE, KeyCode::F(6)) => Message::Zen,
                _ => Message::Batch(vec![]),
            };
            if !matches!(shortcut, Message::Batch(_)) {
                state.pending_keys.clear();
                return Some(shortcut);
            }
        }
        // Vim normal-mode inputs no static binding can express: a pending
        // replace/find/text-object target, or count digits.
        if matches!(state.active_component(), ActivePane::NoteEditor) {
            let raw = state
                .tabs
                .active_editor()
                .filter(|editor| editor.is_editing() && editor.vim_mode() && !editor.insert_mode())
                .and_then(|editor| normal_mode_raw_key(editor, &key_event));
            if let Some(message) = raw {
                state.pending_keys.clear();
                return Some(Message::NoteEditor(message));
            }
        }

        match state.active_component() {
            ActivePane::NoteEditor
                if state
                    .tabs
                    .active_editor()
                    .is_some_and(|editor| editor.is_editing() && editor.insert_mode()) =>
            {
                state.pending_keys.clear();
                state
                    .tabs
                    .active_editor()
                    .filter(|editor| state.completion.is_active_for(editor))
                    .and_then(|_| completion::handle_key_event(key_event, &state.completion))
                    .map(Message::Completion)
                    .or_else(|| {
                        let vim_mode = state.tabs.active_editor().is_some_and(|e| e.vim_mode());
                        match vim_mode {
                            true => note_editor::handle_editing_event(key_event),
                            false => note_editor::handle_modeless_editing_event(key_event),
                        }
                        .map(Message::NoteEditor)
                    })
            }
            ActivePane::Input if state.input_modal.is_editing() => {
                state.pending_keys.clear();
                input::handle_editing_event(key_event).map(Message::Input)
            }
            ActivePane::SearchModal => {
                state.pending_keys.clear();
                search::handle_key_event(key_event).map(Message::Search)
            }
            ActivePane::NoteEditor
                if state
                    .tabs
                    .active_editor()
                    .is_some_and(|editor| !editor.is_editing()) =>
            {
                let key = Keystroke::from(key_event);
                state.pending_keys.push(key.clone());
                if let Some(message) = config
                    .note_editor_read
                    .sequence_to_message(&state.pending_keys)
                {
                    state.pending_keys.clear();
                    return Some(message);
                }
                state.pending_keys.pop();
                App::handle_pending_keys(
                    key,
                    config,
                    ActivePane::NoteEditor,
                    &mut state.pending_keys,
                )
            }
            active => App::handle_pending_keys(
                Keystroke::from(key_event),
                config,
                active,
                &mut state.pending_keys,
            ),
        }
    }

    /// Mouse input mirrors the keyboard: every click resolves to a message a
    /// key binding could also send, so there is no mouse-only shortcut past a
    /// confirmation or a guard.
    fn handle_mouse(
        config: &Config,
        state: &mut AppState<'a>,
        mouse: MouseEvent,
    ) -> Option<Message<'a>> {
        let position = Position::new(mouse.column, mouse.row);
        if mouse.kind == MouseEventKind::Moved {
            state.mouse.hover = Some(position);
            return None;
        }
        state.mouse.hover = None;
        if !matches!(
            mouse.kind,
            MouseEventKind::Up(_) | MouseEventKind::Down(MouseButton::Left)
        ) {
            state.mouse.last_down = None;
            state.mouse.tree_click = None;
        }
        if matches!(
            mouse.kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            state.mouse.drag = None;
            state.mouse.link = None;
        }
        let previous_tree = if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
            state.mouse.tree_click.take()
        } else {
            None
        };

        let step = wheel_step();
        let wheel = match mouse.kind {
            MouseEventKind::ScrollUp => -step,
            MouseEventKind::ScrollDown => step,
            _ => 0,
        };
        let left_down = mouse.kind == MouseEventKind::Down(MouseButton::Left);
        let right_down = mouse.kind == MouseEventKind::Down(MouseButton::Right);
        if left_down {
            let overlay = !matches!(
                state.active_component(),
                ActivePane::Explorer | ActivePane::NoteEditor | ActivePane::Outline
            ) || state.unsaved_modal.is_visible();
            if !overlay
                && state
                    .mouse
                    .overlay_press
                    .take()
                    .is_some_and(|(at, p)| p == position && at.elapsed() < DOUBLE_CLICK)
            {
                return None;
            }
            if overlay {
                state.mouse.overlay_press = Some((Instant::now(), position));
                state.mouse.last_down = None;
            }
        } else if wheel != 0 || right_down {
            state.mouse.overlay_press = None
        }

        let repeat = |message: Message<'a>, times: i32| {
            Message::Batch(vec![message; times.unsigned_abs() as usize])
        };

        if state.unsaved_modal.is_visible() {
            return None;
        }
        if state.confirm.visible {
            return left_down.then_some(Message::Confirm(confirm_modal::Message::Click(position)));
        }
        if state.picker.visible {
            let list = state.picker.list_area;
            if let Some(index) = state.picker.hit(position) {
                let new_tab = mouse.kind == MouseEventKind::Down(MouseButton::Middle)
                    || (left_down
                        && mouse
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER));
                if new_tab && state.picker.preview {
                    let action = state.picker.action_at(index)?;
                    state.picker.close();
                    return Some(Message::InNewTab(Box::new(action)));
                }
                if left_down {
                    return Some(Message::Picker(picker::Message::Pick {
                        row: position.y - list.y,
                        accept: true,
                    }));
                }
            }
            if matches!(mouse.kind, MouseEventKind::Down(_))
                && !state.picker.area.contains(position)
            {
                return Some(Message::Picker(picker::Message::Close));
            }
            if wheel != 0 && state.picker.preview_area.contains(position) {
                state.picker.scroll_preview(wheel);
                return None;
            }
            if wheel != 0 && state.picker.area.contains(position) {
                return Some(Message::Picker(picker::Message::Scroll(wheel)));
            }
            return None;
        }

        // Route only to the foreground surface.
        let step = |up: Message<'a>, down: Message<'a>| {
            (wheel != 0).then(|| repeat(if wheel < 0 { up } else { down }, wheel))
        };
        match state.active_component() {
            ActivePane::DebugLogModal => {
                return step(
                    Message::DebugLog(debug_log::Message::ScrollUp(ScrollAmount::One)),
                    Message::DebugLog(debug_log::Message::ScrollDown(ScrollAmount::One)),
                )
            }
            ActivePane::HelpModal => {
                if left_down
                    && !help_modal::modal_area(Rect::new(
                        0,
                        0,
                        state.screen_size.width,
                        state.screen_size.height,
                    ))
                    .contains(position)
                {
                    return Some(Message::HelpModal(help_modal::Message::Close));
                }
                return step(
                    Message::HelpModal(help_modal::Message::ScrollUp(ScrollAmount::One)),
                    Message::HelpModal(help_modal::Message::ScrollDown(ScrollAmount::One)),
                );
            }
            ActivePane::SearchModal => {
                if left_down {
                    if let Some(i) = state.search.row_at(position) {
                        state.search.pick(i);
                        return Some(Message::Search(search::Message::Select));
                    }
                    if !state.search.panel.contains(position) {
                        return Some(Message::Search(search::Message::Close));
                    }
                }
                return step(
                    Message::Search(search::Message::Up),
                    Message::Search(search::Message::Down),
                );
            }
            ActivePane::ThemeSelectorModal => {
                if left_down {
                    let v = &mut state.theme_selector_modal.theme_selector_state;
                    if let Some(i) = row_at(v.rows, v.list_state.offset(), v.items.len(), position)
                    {
                        v.list_state.select(Some(i));
                        return Some(Message::ThemeSelectorModal(
                            theme_selector_modal::Message::Select,
                        ));
                    }
                    if !v.panel.contains(position) {
                        return Some(Message::ThemeSelectorModal(
                            theme_selector_modal::Message::Close,
                        ));
                    }
                }
                return step(
                    Message::ThemeSelectorModal(theme_selector_modal::Message::Up),
                    Message::ThemeSelectorModal(theme_selector_modal::Message::Down),
                );
            }
            ActivePane::VaultSelectorModal => {
                if left_down {
                    let v = &mut state.vault_selector_modal.vault_selector_state;
                    if let Some(i) = row_at(v.rows, v.list_state.offset(), v.items.len(), position)
                    {
                        v.list_state.select(Some(i));
                        return Some(Message::VaultSelectorModal(
                            vault_selector_modal::Message::Select,
                        ));
                    }
                    if !v.panel.contains(position) {
                        return Some(Message::VaultSelectorModal(
                            vault_selector_modal::Message::Close,
                        ));
                    }
                }
                return step(
                    Message::VaultSelectorModal(vault_selector_modal::Message::Up),
                    Message::VaultSelectorModal(vault_selector_modal::Message::Down),
                );
            }
            ActivePane::Splash => {
                if left_down {
                    let v = &mut state.splash_modal.vault_selector_state;
                    if let Some(i) = row_at(v.rows, v.list_state.offset(), v.items.len(), position)
                    {
                        v.list_state.select(Some(i));
                        return Some(Message::Splash(splash_modal::Message::Open));
                    }
                }
                return step(
                    Message::Splash(splash_modal::Message::Up),
                    Message::Splash(splash_modal::Message::Down),
                );
            }
            ActivePane::Input => {
                if left_down && state.input_modal.panel.contains(position) {
                    state.input_modal.place(position);
                    return None;
                }
                return left_down.then_some(Message::Input(input::Message::Cancel));
            }
            _ => {}
        }

        let regions = state.regions.clone();
        let explorer_open = state.explorer.is_open();
        if left_down {
            if let Some((_, v)) = regions.shortcuts.iter().find(|(r, _)| r.contains(position)) {
                return Some(Message::Desk(v.clone()));
            }
        }
        let on_explorer_edge = regions.explorer.is_some_and(|area| {
            explorer_open
                && state.explorer.visibility == Visibility::Visible
                && position.x + 1 == area.right()
                && area.contains(position)
        });
        let on_outline_edge = state.outline.is_open()
            && position.x == regions.outline.x
            && regions.outline.contains(position);

        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((from, new_tab)) = state.mouse.link.take() {
                    if from == position {
                        state.mouse.link = Some((from, new_tab));
                        return None;
                    }
                    state.mouse.drag = Some(Drag::Editor);
                    return Some(Message::Batch(vec![
                        Message::FocusPane(ActivePane::NoteEditor),
                        Message::NoteEditor(note_editor::Message::MouseClick {
                            col: from.x,
                            row: from.y,
                        }),
                        Message::NoteEditor(note_editor::Message::MouseDrag {
                            col: position.x,
                            row: position.y,
                        }),
                    ]));
                }
                let content = regions.content;
                match state.mouse.drag {
                    Some(Drag::ExplorerEdge) => {
                        let max = content
                            .width
                            .saturating_sub(30)
                            .max(config::PaneWidths::MIN);
                        state.pane_widths.explorer = (position.x.saturating_sub(content.x) + 1)
                            .clamp(config::PaneWidths::MIN, max);
                    }
                    Some(Drag::OutlineEdge) => {
                        let max = content
                            .width
                            .saturating_sub(30)
                            .max(config::PaneWidths::MIN);
                        state.pane_widths.outline = content
                            .right()
                            .saturating_sub(position.x)
                            .clamp(config::PaneWidths::MIN, max);
                    }
                    Some(Drag::Editor) => {
                        return Some(Message::NoteEditor(note_editor::Message::MouseDrag {
                            col: position.x,
                            row: position.y,
                        }));
                    }
                    None => {}
                }
                return None;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some((from, new_tab)) = state.mouse.link.take() {
                    state.mouse.last_down = None;
                    if from == position {
                        let follow = Message::NoteEditor(note_editor::Message::MouseFollowLink {
                            col: from.x,
                            row: from.y,
                        });
                        return Some(Message::Batch(vec![
                            Message::FocusPane(ActivePane::NoteEditor),
                            if new_tab {
                                Message::InNewTab(Box::new(follow))
                            } else {
                                follow
                            },
                        ]));
                    }
                    return None;
                }
                if matches!(
                    state.mouse.drag,
                    Some(Drag::ExplorerEdge | Drag::OutlineEdge)
                ) {
                    state.pane_widths.save();
                }
                state.mouse.drag = None;
                return None;
            }
            _ => {}
        }

        let clicks = if left_down {
            state.mouse.press(position, Instant::now())
        } else {
            0
        };

        if left_down && (on_explorer_edge || on_outline_edge) {
            if clicks >= 2 {
                let defaults = config::PaneWidths::default();
                if on_explorer_edge {
                    state.pane_widths.explorer = defaults.explorer;
                } else {
                    state.pane_widths.outline = defaults.outline;
                }
                state.pane_widths.save();
            } else {
                state.mouse.drag = Some(if on_explorer_edge {
                    Drag::ExplorerEdge
                } else {
                    Drag::OutlineEdge
                });
            }
            return None;
        }

        if regions.header.contains(position) {
            if left_down && state.workspace == Workspace::Vault && !state.tabs.is_empty() {
                let [back, next] = pointer::arrows(regions.header);
                if back.contains(position) {
                    return Some(Message::HistoryBack);
                }
                if next.contains(position) {
                    return Some(Message::HistoryForward);
                }
            }
            let tab = header::tab_at(
                regions.header,
                config.symbols.preset,
                &state.tabs,
                position.x,
            );
            return match (mouse.kind, tab) {
                (MouseEventKind::Down(MouseButton::Left), Some(index)) => {
                    Some(Message::FocusTab(index))
                }
                (MouseEventKind::Down(MouseButton::Middle), Some(index)) => {
                    Some(Message::Batch(vec![
                        Message::FocusTab(index),
                        Message::CloseTab,
                    ]))
                }
                _ => None,
            };
        }

        if left_down {
            if let Some(index) = regions
                .hints
                .iter()
                .position(|area| area.contains(position))
            {
                return state.hints.get(index).map(|hint| hint.message.clone());
            }
        }

        if regions.explorer.is_some_and(|area| area.contains(position)) {
            if !explorer_open {
                return left_down.then_some(Message::Explorer(explorer::Message::Toggle));
            }
            let list = state.explorer.list_area;
            let row = position.y.saturating_sub(list.y);
            let focus = Message::FocusPane(ActivePane::Explorer);
            if wheel != 0 {
                state.explorer.scroll_view(wheel);
                return None;
            }
            if !list.contains(position) {
                if left_down && position.y + 1 == list.y && position.x + 3 >= list.right() {
                    return Some(Message::Explorer(explorer::Message::Toggle));
                }
                return (left_down || right_down).then_some(focus);
            }
            let new_tab_click = mouse.kind == MouseEventKind::Down(MouseButton::Middle)
                || (left_down
                    && mouse
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER));
            if new_tab_click && state.explorer.select_visible_row(row) {
                return Some(Message::Batch(vec![
                    focus,
                    Message::InNewTab(Box::new(Message::Explorer(explorer::Message::Enter))),
                ]));
            }
            if left_down {
                let i = state.explorer.list_state.offset() + usize::from(row);
                let item = &state.explorer.flat_items.get(i)?.0;
                let now = Instant::now();
                let double = previous_tree.is_some_and(|(time, path)| {
                    now.duration_since(time) < DOUBLE_CLICK && path == item.path()
                });
                if double {
                    if item.is_dir() {
                        return None;
                    }
                    if state
                        .tabs
                        .active_note()
                        .is_some_and(|n| n.path() == item.path())
                    {
                        return Some(Message::FocusPane(ActivePane::NoteEditor));
                    }
                }
                state.mouse.tree_click = Some((now, item.path().to_owned()));
                return Some(Message::Batch(vec![
                    focus,
                    Message::Explorer(explorer::Message::ClickRow { row, open: false }),
                ]));
            }
            if right_down && state.explorer.select_visible_row(row) {
                let items = state
                    .explorer
                    .current_item()
                    .map(|item| actions::explorer_menu(config, item))
                    .unwrap_or_default();
                state.picker.open(Spec {
                    title: String::new(),
                    items,
                    filterable: false,
                    placement: Placement::At(position),
                    empty_text: String::new(),
                });
                return Some(focus);
            }
            return None;
        }

        if regions.outline.contains(position) {
            if !state.outline.is_open() {
                return left_down.then_some(Message::Outline(outline::Message::Toggle));
            }
            if wheel != 0 {
                return Some(repeat(
                    Message::Outline(if wheel < 0 {
                        outline::Message::Up
                    } else {
                        outline::Message::Down
                    }),
                    wheel,
                ));
            }
            let list = state.outline.list_area;
            if left_down && list.contains(position) {
                return Some(Message::Batch(vec![
                    Message::FocusPane(ActivePane::Outline),
                    Message::Outline(outline::Message::ClickRow(position.y - list.y)),
                ]));
            }
            return left_down.then_some(Message::FocusPane(ActivePane::Outline));
        }

        if regions.note.contains(position) {
            return App::handle_editor_mouse(config, state, mouse, position, clicks, wheel);
        }

        None
    }

    fn handle_editor_mouse(
        config: &Config,
        state: &mut AppState<'a>,
        mouse: MouseEvent,
        position: Position,
        clicks: u8,
        wheel: i32,
    ) -> Option<Message<'a>> {
        if wheel != 0 {
            return Some(Message::NoteEditor(note_editor::Message::MouseScroll(
                wheel,
            )));
        }
        let editor = state.tabs.active_editor()?;
        let editing = editor.is_editing();
        let (col, row) = (position.x, position.y);
        let focus = Message::FocusPane(ActivePane::NoteEditor);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                state.mouse.drag = Some(Drag::Editor);
                // Reading view behaves like a rendered page: a click on a link
                // follows it. In the editor a click must place the cursor
                // inside the link text instead, so there it takes Ctrl/Cmd.
                let follow = !editing
                    || mouse
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
                if clicks == 1 && follow && editor.link_at(col, row).is_some() {
                    state.mouse.drag = None;
                    state.mouse.link = Some((
                        position,
                        !editing
                            && mouse
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER),
                    ));
                    return None;
                }
                let click = match clicks {
                    2 => note_editor::Message::MouseDoubleClick { col, row },
                    3 => note_editor::Message::MouseTripleClick { col, row },
                    _ => note_editor::Message::MouseClick { col, row },
                };
                Some(Message::Batch(vec![focus, Message::NoteEditor(click)]))
            }
            MouseEventKind::Down(MouseButton::Middle) if editor.link_at(col, row).is_some() => {
                Some(Message::InNewTab(Box::new(Message::NoteEditor(
                    note_editor::Message::MouseFollowLink { col, row },
                ))))
            }
            MouseEventKind::Down(MouseButton::Right) => {
                let link = editor.link_at(col, row);
                let selection = editor.selected_text().filter(|text| !text.is_empty());
                let items = actions::editor_menu(config, editing, link, selection);
                state.picker.open(Spec {
                    title: String::new(),
                    items,
                    filterable: false,
                    placement: Placement::At(position),
                    empty_text: String::new(),
                });
                Some(focus)
            }
            _ => None,
        }
    }

    fn handle_pending_keys(
        key: Keystroke,
        config: &'a Config,
        active: ActivePane,
        pending_keys: &mut Vec<Keystroke>,
    ) -> Option<Message<'a>> {
        pending_keys.push(key.clone());
        let section = active_config_section(config, active);

        let global_message = config.global.sequence_to_message(pending_keys);
        if global_message.is_some() {
            pending_keys.clear();
            return global_message;
        }

        let section_message = section.sequence_to_message(pending_keys);
        if section_message.is_some() {
            pending_keys.clear();
            return section_message;
        }

        let is_sequence_prefix = config.global.is_sequence_prefix(pending_keys)
            || section.is_sequence_prefix(pending_keys);

        if is_sequence_prefix {
            return None;
        }

        let is_sequence = pending_keys.len() > 1;

        pending_keys.clear();
        is_sequence
            .then(|| App::handle_pending_keys(key, config, active, pending_keys))
            .flatten()
    }

    fn update(
        terminal: &Arc<Mutex<DefaultTerminal>>,
        config: &Config,
        state: &mut AppState<'a>,
        message: Option<Message<'a>>,
    ) -> Option<Message<'a>> {
        let message = message?;
        autosave_on_leave(config, state, &message);
        match message {
            Message::Batch(messages) => {
                for msg in messages {
                    let mut next = Some(msg);
                    while next.is_some() {
                        next = App::update(terminal, config, state, next);
                    }
                }
            }
            Message::Quit => request_quit(state),
            Message::Resize(size) => state.screen_size = size,
            Message::RefreshVault { rename, select } => {
                if let Some((old, new)) = &rename {
                    // FIXME: Handle error propagation when wiki link update fails
                    if let Err(error) = obsidian::vault::update_wiki_links(state.vault(), old, new)
                    {
                        warn!(?error, "failed to update wiki links");
                    }
                    let name = new
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .unwrap_or_default();
                    state.tabs.rename(old, new, name);
                    desk::rename(state, old, new);
                }
                state.explorer.with_entries(state.vault.entries(), select);
                debug!(?rename, "refreshed vault");

                // Reload the note editor for the currently selected note
                let selected_note = if state
                    .explorer
                    .list_state
                    .selected()
                    .zip(state.explorer.selected_item_index)
                    .is_some_and(|(a, b)| a == b)
                {
                    if let Some(Item::File { note, .. }) = state.explorer.current_item() {
                        Some(SelectedNote::from(note))
                    } else {
                        None
                    }
                } else {
                    state.tabs.active_note().cloned()
                };

                if let Some(note) = selected_note {
                    return Some(Message::Batch(vec![
                        Message::SelectNote(note),
                        Message::SetActivePane(ActivePane::Explorer),
                    ]));
                }
                return Some(Message::SetActivePane(ActivePane::Explorer));
            }
            Message::RescanVault(entries) => {
                state.explorer.refresh_entries(entries);
                debug!("rescanned vault after watcher change");
            }
            Message::CreateUntitledNote => {
                let path = match state.explorer.current_item() {
                    Some(Item::Directory { path, .. }) => path,
                    Some(Item::File { note, .. }) => {
                        note.path().parent().unwrap_or(&state.vault.path)
                    }
                    _ => &state.vault.path,
                };
                match create_untitled_note(path) {
                    Ok(note) => {
                        info!(path = %note.path().display(), "created note");
                        return Some(Message::Batch(vec![
                            Message::Explorer(explorer::Message::Open),
                            Message::RefreshVault {
                                rename: None,
                                select: Some(note.path().to_path_buf()),
                            },
                            Message::Toast(toast::Message::Create(toast::Toast::success(
                                "Note created",
                                Duration::from_secs(2),
                            ))),
                            Message::SelectNote(note.into()),
                        ]));
                    }
                    Err(error) => {
                        error!(?error, "failed to create note");
                        return Some(Message::Toast(toast::Message::Create(toast::Toast::error(
                            "Failed to create a new note",
                            Duration::from_secs(2),
                        ))));
                    }
                }
            }
            Message::CreateUntitledFolder => {
                let path = match state.explorer.current_item() {
                    Some(Item::Directory { path, .. }) => path,
                    Some(Item::File { note, .. }) => {
                        note.path().parent().unwrap_or(&state.vault.path)
                    }
                    _ => &state.vault.path,
                };
                match create_untitled_dir(path) {
                    Ok(note) => {
                        info!(path = %note.path().display(), "created folder");
                        return Some(Message::Batch(vec![
                            Message::Explorer(explorer::Message::Open),
                            Message::RefreshVault {
                                rename: None,
                                select: Some(note.path().to_path_buf()),
                            },
                            Message::Toast(toast::Message::Create(toast::Toast::success(
                                "Folder created",
                                Duration::from_secs(2),
                            ))),
                        ]));
                    }
                    Err(error) => {
                        error!(?error, "failed to create folder");
                        return Some(Message::Toast(toast::Message::Create(toast::Toast::error(
                            "Failed to create a new folder",
                            Duration::from_secs(2),
                        ))));
                    }
                }
            }
            Message::SetActivePane(active_pane) => {
                let active_pane = match (state.workspace, active_pane) {
                    (Workspace::File, ActivePane::Explorer) => match state.active_pane {
                        ActivePane::NoteEditor => ActivePane::Outline,
                        _ => ActivePane::NoteEditor,
                    },
                    _ => active_pane,
                };
                match active_pane {
                    ActivePane::Explorer => {
                        state.active_pane = active_pane;
                        // TODO: use event/message
                        state.explorer.set_active(true);
                    }
                    ActivePane::NoteEditor => {
                        state.active_pane = active_pane;
                        // TODO: use event/message
                        if let Some(editor) = state.tabs.active_editor_mut() {
                            editor.set_active(true);
                        }
                        if state.explorer.visibility == Visibility::FullWidth {
                            return Some(Message::Explorer(explorer::Message::HidePane));
                        }
                    }
                    ActivePane::Outline => {
                        state.active_pane = active_pane;
                        // TODO: use event/message
                        state.outline.set_active(true);
                    }
                    ActivePane::Input => {
                        state.active_pane = active_pane;
                    }
                    _ => {}
                }
            }
            Message::OpenVault(vault) => {
                info!(vault = %vault.name, "opened vault");
                if config.tabs_sync == TabsSync::Write {
                    save_workspace(state);
                }
                state.workspace_dirty = false;
                state.workspace = Workspace::Vault;
                desk::flush(state);
                state.history = History::default();
                state.zen = None;
                state.worker = None;
                state.vault = vault.clone();
                let entries = vault.entries();
                state.tabs = Tabs::default();
                if config.tabs_sync != TabsSync::Off {
                    seed_tabs_from_workspace(state, vault, &entries);
                }
                state.explorer = ExplorerState::new(&vault.name, entries, &config.symbols);
                desk::load(state);
                sync_explorer_to_active_tab(state);
                rebuild_outline(state, config);
                apply_theme(state, state.theme);
                return Some(Message::SetActivePane(ActivePane::Explorer));
            }
            Message::SelectNote(selected_note) => {
                info!(note = %selected_note.name, "selected note");
                let previous = state
                    .tabs
                    .active_note()
                    .map(|note| note.path().to_path_buf());
                if !state.history.navigating
                    && previous
                        .as_deref()
                        .is_some_and(|path| path != selected_note.path())
                {
                    state.history.back.extend(previous);
                    state.history.forward.clear();
                }
                state.history.navigating = false;
                let is_different = state
                    .tabs
                    .active_note()
                    .is_some_and(|note| note.content != selected_note.content);

                let open_in = match std::mem::take(&mut state.open_in_new_tab) {
                    true => OpenIn::NewTab,
                    false => OpenIn::CurrentTab,
                };
                open_note(state, config, selected_note, open_in);
                desk::visit(state);

                rebuild_outline(state, config);

                apply_theme(state, state.theme);

                if state.explorer.visibility == Visibility::FullWidth && is_different {
                    return Some(Message::Explorer(explorer::Message::HidePane));
                }
            }
            Message::JumpToLine { line, column } => {
                if let Some(editor) = state.tabs.active_editor_mut() {
                    editor.jump_to_line(line, column);
                }
            }
            Message::UpdateSelectedNoteContent((updated_content, nodes)) => {
                if let Some(selected_note) = state.tabs.active_note_mut() {
                    selected_note.content = updated_content;
                    return nodes.map(|nodes| Message::Outline(outline::Message::SetNodes(nodes)));
                }
            }
            Message::TabNext => {
                state.tabs.next();
                hydrate_active_tab(state, config);
                desk::visit(state);
                focus_active_editor(state);
                sync_explorer_to_active_tab(state);
                rebuild_outline(state, config);
                state.workspace_dirty = true;
            }
            Message::TabPrevious => {
                state.tabs.prev();
                hydrate_active_tab(state, config);
                desk::visit(state);
                focus_active_editor(state);
                sync_explorer_to_active_tab(state);
                rebuild_outline(state, config);
                state.workspace_dirty = true;
            }
            Message::CloseTab => request_close_tab(state, config),
            Message::UnsavedModal(message) => return resolve_unsaved(state, config, message),
            Message::Exec(command) => {
                let (note_name, note_path) = state
                    .tabs
                    .active_note()
                    .map(|note| (note.name(), note.path().to_string_lossy()))
                    .unwrap_or_default();

                // Hold the lock so the flush thread pauses while the editor runs.
                let mut terminal = terminal.lock().unwrap_or_else(|poison| poison.into_inner());
                return command::sync_command(
                    &mut terminal,
                    command,
                    &state.vault.name,
                    note_name,
                    &note_path,
                );
            }

            Message::Spawn(command) => {
                let (note_name, note_path) = state
                    .tabs
                    .active_note()
                    .map(|note| (note.name(), note.path().to_string_lossy()))
                    .unwrap_or_default();

                return command::spawn_command(command, &state.vault.name, note_name, &note_path);
            }

            Message::FollowLink(note_editor::LinkTarget::Url(url)) => {
                return command::open_url(&url, &state.opener_failures);
            }
            Message::FollowLink(note_editor::LinkTarget::Wikilink(name)) => {
                // The explorer tree is a few hundred milliseconds behind the disk at
                // worst, so fall back to a walk before creating a duplicate note.
                let note = state
                    .explorer
                    .find_note(&name)
                    .cloned()
                    .or_else(|| state.vault.find_note(&name));
                if let Some(note) = note {
                    state.explorer.reveal_path(note.path());
                    return Some(Message::SelectNote(note.into()));
                }
                let directory = state
                    .tabs
                    .active_note()
                    .and_then(|note| note.path().parent())
                    .unwrap_or(&state.vault.path);
                match create_note(directory, &name) {
                    Ok(note) => {
                        info!(path = %note.path().display(), "created note from wiki link");
                        return Some(Message::Batch(vec![
                            Message::RefreshVault {
                                rename: None,
                                select: Some(note.path().to_path_buf()),
                            },
                            Message::SelectNote(note.into()),
                            Message::Toast(toast::Message::Create(toast::Toast::success(
                                "Note created",
                                Duration::from_secs(2),
                            ))),
                        ]));
                    }
                    Err(error) => {
                        error!(?error, name, "failed to create note from wiki link");
                        return Some(Message::Toast(toast::Message::Create(toast::Toast::error(
                            "Failed to create note",
                            Duration::from_secs(2),
                        ))));
                    }
                }
            }

            Message::CopyToClipboard(text) => {
                let toast = match crate::clipboard::copy(&text) {
                    Ok(_) => Toast::success("Yanked to clipboard", Duration::from_secs(2)),
                    Err(_) => Toast::error("Failed to copy to clipboard", Duration::from_secs(2)),
                };
                return Some(Message::Toast(toast::Message::Create(toast)));
            }

            Message::HelpModal(message) => {
                return help_modal::update(&message, state.screen_size, &mut state.help_modal);
            }
            Message::OpenPalette => {
                if state.splash_modal.visible {
                    return None;
                }
                let mut items = actions::palette(
                    config,
                    actions::PaletteContext {
                        has_note: state.tabs.active_note().is_some(),
                        explorer_item: state.explorer.current_item(),
                        editing: state.tabs.active_editor().is_some_and(|e| e.is_editing()),
                    },
                );
                if state.workspace == Workspace::Vault {
                    items.extend(desk::commands());
                }
                state.picker.open(Spec {
                    title: "コマンド".into(),
                    items,
                    filterable: true,
                    placement: Placement::Center,
                    empty_text: "該当するコマンドなし".into(),
                });
            }
            Message::OpenSwitcher => desk::show(state, None),
            Message::Desk(v) => desk::show(state, Some(v)),
            Message::Star => desk::toggle(state, false),
            Message::MarkUnread => desk::toggle(state, true),
            Message::Zen => {
                if let Some((vis, outline, pane)) = state.zen.take() {
                    state.explorer.visibility = vis;
                    if outline {
                        state.outline.open()
                    } else {
                        state.outline.close()
                    }
                    return Some(Message::FocusPane(pane));
                } else if !state.tabs.is_empty() {
                    state.zen = Some((
                        state.explorer.visibility,
                        state.outline.is_open(),
                        state.active_pane,
                    ));
                    state.explorer.visibility = Visibility::Hidden;
                    state.outline.close();
                    return Some(Message::FocusPane(ActivePane::NoteEditor));
                }
            }
            Message::OpenBacklinks => {
                let note = state.tabs.active_note()?;
                let name = note.name().to_string();
                let items = backlink_items(&state.explorer.notes(), &name, note.path());
                state.picker.open(Spec {
                    title: format!("被リンク: {name}（{}件）", items.len()),
                    items,
                    filterable: true,
                    placement: Placement::Center,
                    empty_text: "このノートへのリンクはありません".into(),
                });
            }
            Message::OpenMovePicker => {
                let item = state.explorer.current_item()?;
                let source = item.path().to_path_buf();
                let name = source
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let items = actions::move_targets(
                    &state.vault.path,
                    &state.vault.name,
                    state.explorer.directories(),
                    &source,
                );
                state.picker.open(Spec {
                    title: format!("「{name}」の移動先"),
                    items,
                    filterable: true,
                    placement: Placement::Center,
                    empty_text: "移動できるフォルダがありません".into(),
                });
            }
            Message::Picker(message) => return picker::update(message, &mut state.picker),
            Message::Confirm(message) => return confirm_modal::update(message, &mut state.confirm),
            Message::RequestDelete => {
                let item = state.explorer.current_item()?;
                let path = item.path().to_path_buf();
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let kind = match item {
                    Item::Directory { .. } => "フォルダ",
                    Item::File { .. } => "ノート",
                };
                state.confirm.open(
                    format!("{kind}を削除"),
                    format!("「{name}」を vault の .trash フォルダへ移動します。Obsidian のゴミ箱と同じ場所なので、そこから戻せます。"),
                    "削除",
                    Message::DeleteEntry(path),
                );
            }
            Message::DeleteEntry(path) => {
                let result = basalt_core::obsidian::VaultEntry::try_from(path.as_path())
                    .and_then(|entry| state.vault.trash(entry));
                return Some(match result {
                    // Not RefreshVault: that re-opens whatever row the cursor
                    // lands on, which after a delete is an unrelated note.
                    Ok(_) => {
                        state.tabs.close_under(&path);
                        hydrate_active_tab(state, config);
                        state.explorer.refresh_entries(state.vault.entries());
                        if state
                            .explorer
                            .selected_item_path
                            .as_deref()
                            .is_some_and(|selected| selected.starts_with(&path))
                        {
                            state.explorer.selected_item_path = None;
                            state.explorer.selected_item_index = None;
                            state.explorer.selected_note = None;
                        }
                        sync_explorer_to_active_tab(state);
                        rebuild_outline(state, config);
                        state.workspace_dirty = true;
                        Message::Toast(toast::Message::Create(Toast::success(
                            ".trash へ移動しました",
                            Duration::from_secs(2),
                        )))
                    }
                    Err(error) => {
                        error!(?error, path = %path.display(), "failed to delete");
                        Message::Toast(toast::Message::Create(Toast::error(
                            &format!("削除できませんでした: {error}"),
                            Duration::from_secs(3),
                        )))
                    }
                });
            }
            Message::MoveEntry { from, to_dir } => {
                let file_name = from.file_name()?;
                let to = to_dir.join(file_name);
                if to.exists() {
                    return Some(Message::Toast(toast::Message::Create(Toast::error(
                        "移動先に同じ名前があります",
                        Duration::from_secs(3),
                    ))));
                }
                return Some(match fs::rename(&from, &to) {
                    // Wikilinks resolve by note name, which a move keeps, so
                    // no link rewriting is needed (unlike a rename).
                    Ok(_) => {
                        state.tabs.rebase(&from, &to);
                        if let Some(selected) = state.explorer.selected_item_path.clone() {
                            if let Ok(rest) = selected.strip_prefix(&from) {
                                state.explorer.selected_item_path =
                                    Some(if rest.as_os_str().is_empty() {
                                        to.clone()
                                    } else {
                                        to.join(rest)
                                    });
                            }
                        }
                        state.explorer.refresh_entries(state.vault.entries());
                        state.explorer.reveal_path(&to);
                        state.workspace_dirty = true;
                        Message::Toast(toast::Message::Create(Toast::success(
                            "移動しました",
                            Duration::from_secs(2),
                        )))
                    }
                    Err(error) => Message::Toast(toast::Message::Create(Toast::error(
                        &format!("移動できませんでした: {error}"),
                        Duration::from_secs(3),
                    ))),
                });
            }
            Message::NewNotePrompt => {
                if state.workspace == Workspace::File || state.splash_modal.visible {
                    return None;
                }
                let dir = state.explorer.target_dir(&state.vault.path);
                let relative = dir
                    .strip_prefix(&state.vault.path)
                    .ok()
                    .map(|path| path.display().to_string())
                    .filter(|path| !path.is_empty())
                    .unwrap_or_else(|| "ルート".into());
                let row = state.explorer.list_state.selected().unwrap_or(0) + 2;
                let row = row.saturating_sub(state.explorer.list_state.offset());
                if state.explorer.visibility == Visibility::Hidden {
                    state.explorer.visibility = Visibility::Visible;
                }
                return Some(Message::Input(input::Message::Open(
                    input::InputModalConfig {
                        position: Position::new(2, row as u16),
                        label: format!("新規ノート（{relative}）"),
                        initial_input: String::new(),
                        callback: input::Callback::CreateNote(dir),
                    },
                )));
            }
            Message::OpenNote(path) => {
                let content = match fs::read_to_string(&path) {
                    Ok(content) => content,
                    Err(error) => {
                        return Some(Message::Toast(toast::Message::Create(Toast::error(
                            &format!("開けませんでした: {error}"),
                            Duration::from_secs(3),
                        ))));
                    }
                };
                let name = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                state.explorer.reveal_path(&path);
                return Some(Message::Batch(vec![
                    Message::SelectNote(SelectedNote::new(&name, &path, &content)),
                    Message::FocusPane(ActivePane::NoteEditor),
                ]));
            }
            Message::CloseOtherTabs => {
                if config.autosave {
                    let saved = state.tabs.autosave_all();
                    record_autosaves(state, saved);
                }
                let unsaved =
                    state.tabs.modified_count() - usize::from(state.tabs.active_modified());
                if unsaved > 0 {
                    return Some(Message::Toast(toast::Message::Create(Toast::warn(
                        &format!("未保存のタブが {unsaved} 個あるので閉じませんでした"),
                        Duration::from_secs(3),
                    ))));
                }
                let closed = state.tabs.close_others();
                state.workspace_dirty = true;
                return Some(Message::Toast(toast::Message::Create(Toast::info(
                    &format!("タブを {closed} 個閉じました"),
                    Duration::from_secs(2),
                ))));
            }
            Message::InNewTab(message) => {
                state.open_in_new_tab = true;
                let mut next = Some(*message);
                while next.is_some() {
                    next = App::update(terminal, config, state, next);
                }
                state.open_in_new_tab = false;
            }
            Message::FocusPane(pane) => {
                state.explorer.set_active(false);
                state.outline.set_active(false);
                if let Some(editor) = state.tabs.active_editor_mut() {
                    editor.set_active(false);
                }
                return Some(Message::SetActivePane(pane));
            }
            Message::FocusTab(index) => {
                state.tabs.focus(index);
                hydrate_active_tab(state, config);
                desk::visit(state);
                sync_explorer_to_active_tab(state);
                rebuild_outline(state, config);
                state.workspace_dirty = true;
                return Some(Message::FocusPane(ActivePane::NoteEditor));
            }
            Message::HistoryBack | Message::HistoryForward => {
                let back = message == Message::HistoryBack;
                let current = state
                    .tabs
                    .active_note()
                    .map(|note| note.path().to_path_buf());
                let (from, to) = if back {
                    (&mut state.history.back, &mut state.history.forward)
                } else {
                    (&mut state.history.forward, &mut state.history.back)
                };
                // Skip entries deleted or moved since they were visited.
                let target = std::iter::from_fn(|| from.pop()).find(|path| path.exists());
                let Some(target) = target else {
                    return Some(Message::Toast(toast::Message::Create(Toast::info(
                        if back {
                            "これ以上戻れません"
                        } else {
                            "これ以上進めません"
                        },
                        Duration::from_secs(1),
                    ))));
                };
                to.extend(current);
                state.history.navigating = true;
                return Some(Message::OpenNote(target));
            }
            Message::CopyNotePath => {
                let path = state
                    .tabs
                    .active_note()
                    .map(|note| note.path().display().to_string());
                return path.map(Message::CopyToClipboard);
            }
            Message::Paste(text) => return paste_message(state, text),
            Message::Mouse(mouse) => return App::handle_mouse(config, state, mouse),
            Message::VaultSelectorModal(message) => {
                return vault_selector_modal::update(&message, &mut state.vault_selector_modal);
            }
            Message::Search(message) => {
                // No vault is loaded behind the splash, so search has nothing
                // to open over.
                if state.splash_modal.visible {
                    return None;
                }
                return search::update(message, &mut state.search, &state.vault);
            }
            Message::ThemeSelectorModal(message) => {
                return theme_selector_modal::update(
                    &message,
                    &mut state.theme_selector_modal,
                    state.theme,
                );
            }
            Message::PreviewTheme(theme) => apply_theme(state, theme),
            Message::SaveTheme(name) => {
                let toast = match config::save_theme(&name) {
                    Ok(_) => {
                        Toast::success(&format!("Saved theme \"{name}\""), Duration::from_secs(2))
                    }
                    Err(error) => Toast::error(
                        &format!("Could not save theme: {error}"),
                        Duration::from_secs(4),
                    ),
                };
                return Some(Message::Toast(toast::Message::Create(toast)));
            }
            Message::Splash(message) => {
                return splash_modal::update(&message, &mut state.splash_modal);
            }
            Message::Explorer(message) => {
                return explorer::update(&message, state.screen_size, &mut state.explorer);
            }
            Message::Outline(message) => {
                return outline::update(&message, &mut state.outline);
            }
            Message::NoteEditor(message) => {
                let size = state.screen_size;
                if let Some(editor) = state.tabs.active_editor_mut() {
                    let opened = completion::opens_completion(&message);
                    let was_editing = editor.is_editing();
                    let result = note_editor::update(message, size, editor);
                    let stopped_editing = was_editing && !editor.is_editing();
                    completion::sync(&mut state.completion, editor, opened, || {
                        state.explorer.notes()
                    });
                    if config.autosave && stopped_editing {
                        let saved = state.tabs.autosave_active();
                        record_autosaves(state, saved);
                    }
                    return result;
                }
                // With no open tab there is no editor to update, but pane
                // navigation must still work so the user isn't trapped in the
                // empty editor.
                return match message {
                    note_editor::Message::SwitchPaneNext => {
                        Some(Message::SetActivePane(ActivePane::Outline))
                    }
                    note_editor::Message::SwitchPanePrevious => {
                        Some(Message::SetActivePane(ActivePane::Explorer))
                    }
                    note_editor::Message::ToggleExplorer => {
                        Some(Message::Explorer(explorer::Message::Toggle))
                    }
                    note_editor::Message::ToggleOutline => {
                        Some(Message::Outline(outline::Message::Toggle))
                    }
                    _ => None,
                };
            }
            Message::Completion(message) => {
                return match state.tabs.active_editor_mut() {
                    Some(editor) => completion::update(message, &mut state.completion, editor),
                    None => {
                        state.completion.hide();
                        None
                    }
                };
            }
            Message::Input(message) => return input::update(message, &mut state.input_modal),
            Message::DebugLog(message) => {
                return debug_log::update(&message, state.screen_size, &mut state.debug_log_modal);
            }
            Message::Toast(message) => return toast::update(message, &mut state.toasts),
        };

        None
    }

    fn render_splash(
        &self,
        area: Rect,
        buf: &mut Buffer,
        theme: Theme,
        state: &mut SplashModalState<'a>,
    ) {
        let border_modal = self.config.symbols.border_modal.into();
        let vault_active = self.config.symbols.vault_active.clone();
        let preset = self.config.symbols.preset;
        SplashModal::new(border_modal, vault_active, theme, preset).render(area, buf, state)
    }

    fn render_main(&self, area: Rect, buf: &mut Buffer, state: &mut AppState<'a>) {
        let [header, content, statusbar] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .horizontal_margin(1)
        .areas(area);

        Header::new(&self.config.symbols, &state.theme, &state.tabs).render(header, buf);
        pointer::draw_arrows(state, header, buf);

        // Below ~100 columns two fixed 35-column panes would squeeze the note
        // to nothing, so side panes shrink with the terminal instead.
        let widths = state.pane_widths;
        // Leave half the viewport for prose when both sidebars are visible.
        let both_open = matches!(state.workspace, Workspace::Vault)
            && !matches!(state.explorer.visibility, Visibility::Hidden)
            && state.outline.is_open();
        let side_cap = (content.width / if both_open { 4 } else { 3 }).max(config::PaneWidths::MIN);
        let outline_pane = if state.outline.is_open() {
            Constraint::Length(widths.outline.min(side_cap))
        } else {
            Constraint::Length(4)
        };

        let (explorer_pane, note, outline) = match state.workspace {
            Workspace::Vault => {
                let (left, right) = match state.explorer.visibility {
                    Visibility::Hidden => (Constraint::Length(4), Constraint::Fill(1)),
                    Visibility::Visible => (
                        Constraint::Length(widths.explorer.min(side_cap)),
                        Constraint::Fill(1),
                    ),
                    Visibility::FullWidth => (Constraint::Fill(1), Constraint::Length(0)),
                };
                let [explorer_pane, note, outline] =
                    Layout::horizontal([left, right, outline_pane]).areas(content);
                (Some(explorer_pane), note, outline)
            }
            Workspace::File => {
                let [note, outline] =
                    Layout::horizontal([Constraint::Fill(1), outline_pane]).areas(content);
                (None, note, outline)
            }
        };

        let theme = state.theme;
        state.regions = Regions {
            header,
            content,
            explorer: explorer_pane,
            note,
            outline,
            hints: vec![],
            shortcuts: vec![],
        };

        if let Some(mut explorer_pane) = explorer_pane {
            if state.explorer.is_open() && explorer_pane.width >= 16 && explorer_pane.height >= 10 {
                use desk::View;
                use ratatui::style::Stylize;
                let labels = [
                    ("最近", View::Recent),
                    ("★", View::Stars),
                    ("未読", View::Unread),
                    ("分類", View::Projects),
                ];
                let cols = if explorer_pane.width >= 24 { 4 } else { 2 };
                for (i, (label, view)) in labels.into_iter().enumerate() {
                    let i = i as u16;
                    let col = i % cols;
                    let left = col * explorer_pane.width / cols;
                    let right = (col + 1) * explorer_pane.width / cols;
                    let cell = Rect::new(
                        explorer_pane.x + left,
                        explorer_pane.y + i / cols,
                        right - left,
                        1,
                    );
                    let label = if i == 1 && right - left >= 10 {
                        "お気に入り"
                    } else {
                        label
                    };
                    let line = Line::from(label).centered().fg(theme.accent).bold();
                    buf.set_style(cell, Style::new().bg(theme.code_bg));
                    line.render(cell, buf);
                    state.regions.shortcuts.push((cell, view));
                }
                explorer_pane.y += 4 / cols;
                explorer_pane.height -= 4 / cols;
            }
            Explorer::new().render(explorer_pane, buf, &mut state.explorer);
            let border_modal = self.config.symbols.border_modal.into();
            Input::new(border_modal, theme).render(explorer_pane, buf, &mut state.input_modal);
        }

        match state.tabs.active_editor_mut() {
            Some(editor) => NoteEditor::default().render(note, buf, editor),
            None => {
                let mut empty = NoteEditorState::new("", "", Path::new(""), &self.config.symbols);
                empty.set_theme(&theme);
                empty.set_active(state.active_pane == ActivePane::NoteEditor);
                NoteEditor::default().render(note, buf, &mut empty);
                // An empty pane gives no hint how to fill it.
                let lines = [
                    "ノートが開かれていません",
                    "",
                    "Ctrl+P  名前・本文      /  全文検索",
                    "n       新規ノート      :  コマンド一覧",
                    "^R 最近     ^G 登録        ^J 未読",
                    "F2 お気に入り  F3 分類  F4 新着",
                    "^T タブ切替         F6 集中表示",
                ];
                let height = lines.len() as u16;
                let [_, middle, _] = Layout::vertical([
                    Constraint::Fill(1),
                    Constraint::Length(height),
                    Constraint::Fill(1),
                ])
                .areas(note);
                Paragraph::new(lines.map(Line::from).to_vec())
                    .centered()
                    .style(Style::new().fg(theme.muted))
                    .render(middle, buf);
            }
        }
        let mut images = self.images.borrow_mut();
        let deferred = state
            .tabs
            .active_editor()
            .is_some_and(|editor| render_note_images(note, buf, editor, &mut images));
        images.set_deferred_transmit(deferred);
        Outline.render(outline, buf, &mut state.outline);

        let cursor = state
            .tabs
            .active_editor()
            .filter(|editor| state.completion.is_active_for(editor))
            .and_then(|editor| editor.terminal_cursor);
        if let Some(cursor) = cursor {
            let border_modal = self.config.symbols.border_modal.into();
            Dropdown::new(border_modal, theme, cursor).render(content, buf, &mut state.completion);
        }

        let (word_count, char_count) = state
            .tabs
            .active_note()
            .map(|note| {
                let content = note.content.as_str();
                (WordCount::from(content), CharCount::from(content))
            })
            .unwrap_or_default();

        let mode = state
            .tabs
            .active_editor()
            .map(|editor| editor.mode())
            .unwrap_or_default();

        let context = match state.active_component() {
            ActivePane::Explorer => actions::Context::Explorer {
                has_item: state.explorer.current_item().is_some(),
            },
            ActivePane::NoteEditor => {
                actions::editor_context(state.tabs.active_editor().map(|editor| &editor.view))
            }
            ActivePane::Outline => actions::Context::Outline,
            ActivePane::Input => actions::Context::Input,
            ActivePane::Picker => actions::Context::Picker,
            ActivePane::Confirm => actions::Context::Confirm,
            _ => actions::Context::Other,
        };
        state.hints = actions::hints(&self.config, context);

        let mut status_bar_state = StatusBarState::new(
            state.active_component().into(),
            mode,
            word_count.into(),
            char_count.into(),
        )
        .with_hints(
            state
                .hints
                .iter()
                .map(|hint| (hint.key.clone(), hint.label))
                .collect(),
        );

        let status_bar = StatusBar::new(&theme);
        status_bar.render(statusbar, buf, &mut status_bar_state);
        state.regions.hints = status_bar_state.hint_areas;

        self.render_modals(area, buf, state);
        pointer::paint(&self.config, state, buf);
        self.render_toasts(area, buf, state);

        if state.debug_log_modal.visible {
            let border_modal = self.config.symbols.border_modal.into();
            let memory_mb =
                memory_stats::memory_stats().map(|stats| stats.physical_mem as f64 / 1_048_576.0);
            DebugLogModal::new(border_modal, state.theme, memory_mb).render(
                area,
                buf,
                &mut state.debug_log_modal,
            );
        }
    }

    fn render_modals(&self, area: Rect, buf: &mut Buffer, state: &mut AppState<'a>) {
        let theme = state.theme;

        if state.splash_modal.visible {
            self.render_splash(area, buf, theme, &mut state.splash_modal);
        }

        if state.vault_selector_modal.visible {
            let border_modal = self.config.symbols.border_modal.into();
            let vault_active = self.config.symbols.vault_active.clone();
            VaultSelectorModal::new(border_modal, vault_active, theme).render(
                area,
                buf,
                &mut state.vault_selector_modal,
            );
        }

        if state.theme_selector_modal.visible {
            let border_modal = self.config.symbols.border_modal.into();
            ThemeSelectorModal::new(border_modal, theme).render(
                area,
                buf,
                &mut state.theme_selector_modal,
            );
        }

        if state.search.visible {
            let border_modal = self.config.symbols.border_modal.into();
            let prompt = self.config.symbols.search_prompt.clone();
            SearchModal::new(border_modal, theme, prompt).render(area, buf, &mut state.search);
        }

        if state.help_modal.visible {
            let border_modal = self.config.symbols.border_modal.into();
            HelpModal::new(border_modal, theme).render(area, buf, &mut state.help_modal);
        }

        if state.picker.visible {
            let border_modal = self.config.symbols.border_modal.into();
            PickerModal::new(border_modal, theme).render(area, buf, &mut state.picker);
        }

        if state.confirm.visible {
            let border_modal = self.config.symbols.border_modal.into();
            ConfirmModal::new(border_modal, theme).render(area, buf, &mut state.confirm);
        }

        if state.unsaved_modal.is_visible() {
            let border_modal = self.config.symbols.border_modal.into();
            UnsavedModal::new(border_modal, theme).render(area, buf, &mut state.unsaved_modal);
        }
    }

    fn render_toasts(&self, area: Rect, buf: &mut Buffer, state: &mut AppState<'a>) {
        let [_, toast_area] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(TOAST_WIDTH)])
                .horizontal_margin(1)
                .flex(Flex::End)
                .areas(area);

        let mut y_offset: u16 = 0;
        state.toasts.iter().rev().for_each(|toast| {
            let mut toast_area = toast_area;
            toast_area.y += y_offset;
            y_offset += toast.height();
            if toast_area.y >= area.bottom() {
                return;
            }
            let mut toast = toast.clone();
            toast.border_type = self.config.symbols.border_modal.into();
            toast.icon = toast.level_icon(&self.config.symbols);
            toast.theme = state.theme;
            toast.render(toast_area, buf)
        });
    }
}

impl<'a> StatefulWidget for &App<'a> {
    type State = AppState<'a>;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        Block::new()
            .style(Style::new().bg(state.theme.background))
            .render(area, buf);
        self.render_main(area, buf, state);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyModifiers;
    use tempfile::TempDir;

    use super::*;

    fn config(autosave: bool) -> Config<'static> {
        Config {
            autosave,
            ..Config::default()
        }
    }

    fn state_with_edited_tabs(dir: &Path, names: &[&str]) -> AppState<'static> {
        let mut state = AppState {
            active_pane: ActivePane::NoteEditor,
            ..Default::default()
        };
        for name in names {
            let path = dir.join(format!("{name}.md"));
            let mut editor = NoteEditorState::new("", name, &path, &Symbols::unicode());
            editor.splice(0..0, name);
            state.tabs.open(Tab {
                note: SelectedNote::new(name, &path, ""),
                editor: TabEditor::Loaded(Box::new(editor)),
            });
        }
        state
    }

    #[test]
    fn leaving_saves_the_active_note_when_switching_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a", "b"]);

        autosave_on_leave(&config(true), &mut state, &Message::TabNext);

        assert_eq!(fs::read_to_string(dir.path().join("b.md")).unwrap(), "b");
        assert!(!dir.path().join("a.md").exists());
        assert!(state.toasts.is_empty());
    }

    #[test]
    fn leaving_saves_when_focus_leaves_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a"]);

        autosave_on_leave(
            &config(true),
            &mut state,
            &Message::SetActivePane(ActivePane::Explorer),
        );

        assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "a");
    }

    #[test]
    fn leaving_saves_before_running_an_external_command() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a"]);

        autosave_on_leave(&config(true), &mut state, &Message::Exec("vi".into()));

        assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "a");
    }

    #[test]
    fn opening_a_vault_saves_every_modified_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a", "b"]);
        let vault = Vault::default();

        autosave_on_leave(&config(true), &mut state, &Message::OpenVault(&vault));

        assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "a");
        assert_eq!(fs::read_to_string(dir.path().join("b.md")).unwrap(), "b");
    }

    #[test]
    fn leave_autosave_ignores_messages_that_stay_on_the_note() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a"]);
        let same_note = state.tabs.active_note().cloned().unwrap();
        let config = config(true);

        autosave_on_leave(&config, &mut state, &Message::SelectNote(same_note));
        autosave_on_leave(
            &config,
            &mut state,
            &Message::SetActivePane(ActivePane::NoteEditor),
        );
        state.active_pane = ActivePane::Explorer;
        autosave_on_leave(
            &config,
            &mut state,
            &Message::SetActivePane(ActivePane::Outline),
        );

        assert!(!dir.path().join("a.md").exists());
    }

    #[test]
    fn autosave_off_never_saves() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a"]);
        let config = config(false);
        let now = Instant::now();

        autosave_on_leave(&config, &mut state, &Message::TabNext);
        schedule_idle_autosave(&config, &mut state, now);
        autosave_when_idle(&mut state, now + Duration::from_secs(60));

        assert!(state.autosave_deadline.is_none());
        assert!(!dir.path().join("a.md").exists());
    }

    #[test]
    fn idle_saves_every_modified_tab_once_the_delay_passes() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_edited_tabs(dir.path(), &["a", "b"]);
        let config = config(true);
        let now = Instant::now();

        schedule_idle_autosave(&config, &mut state, now);
        autosave_when_idle(&mut state, now + config.autosave_delay / 2);
        assert!(!dir.path().join("a.md").exists());

        schedule_idle_autosave(&config, &mut state, now + config.autosave_delay / 2);
        autosave_when_idle(&mut state, now + config.autosave_delay);
        assert!(!dir.path().join("a.md").exists());

        autosave_when_idle(&mut state, now + config.autosave_delay * 2);
        assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "a");
        assert_eq!(fs::read_to_string(dir.path().join("b.md")).unwrap(), "b");
        assert!(state.autosave_deadline.is_none());
    }

    fn state_with_notes<'a>(config: &Config, dir: &TempDir, names: &[&str]) -> AppState<'a> {
        let mut state = AppState {
            is_running: true,
            ..Default::default()
        };
        for name in names {
            let path = dir.path().join(format!("{name}.md"));
            fs::write(&path, "").unwrap();
            open_note(
                &mut state,
                config,
                SelectedNote::new(name, &path, ""),
                OpenIn::NewTab,
            );
        }
        state
    }

    fn edit_active(state: &mut AppState, text: &str) {
        state.tabs.active_editor_mut().unwrap().splice(0..0, text);
    }

    fn press<'c>(config: &'c Config, state: &mut AppState, code: KeyCode) -> Option<Message<'c>> {
        App::handle_key_event(config, state, KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn quit_without_edits_stops_immediately() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a"]);

        request_quit(&mut state);

        assert!(!state.is_running);
        assert!(!state.unsaved_modal.is_visible());
    }

    #[test]
    fn quit_with_edits_in_a_background_tab_asks_first() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a", "b"]);
        state.tabs.prev();
        edit_active(&mut state, "draft");
        state.tabs.next();

        request_quit(&mut state);

        assert!(state.is_running);
        assert!(state.unsaved_modal.is_visible());
    }

    #[test]
    fn cancel_keeps_running_and_keeps_edits() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a"]);
        edit_active(&mut state, "draft");
        request_quit(&mut state);

        resolve_unsaved(&mut state, &config, unsaved_modal::Message::Cancel);

        assert!(state.is_running);
        assert!(!state.unsaved_modal.is_visible());
        assert_eq!(state.tabs.modified_count(), 1);
    }

    #[test]
    fn discard_quits_without_writing() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a"]);
        edit_active(&mut state, "draft");
        request_quit(&mut state);

        resolve_unsaved(&mut state, &config, unsaved_modal::Message::Discard);

        assert!(!state.is_running);
        assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "");
    }

    #[test]
    fn save_writes_every_tab_then_quits() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a", "b"]);
        edit_active(&mut state, "second");
        state.tabs.prev();
        edit_active(&mut state, "first");
        request_quit(&mut state);

        resolve_unsaved(&mut state, &config, unsaved_modal::Message::Save);

        assert!(!state.is_running);
        assert_eq!(
            fs::read_to_string(dir.path().join("a.md")).unwrap(),
            "first"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("b.md")).unwrap(),
            "second"
        );
    }

    #[test]
    fn failed_save_keeps_running() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a"]);
        edit_active(&mut state, "draft");
        fs::remove_dir_all(dir.path()).unwrap();
        request_quit(&mut state);

        let message = resolve_unsaved(&mut state, &config, unsaved_modal::Message::Save);

        assert!(state.is_running);
        assert!(state.unsaved_modal.is_visible());
        assert!(matches!(message, Some(Message::Toast(_))));
        assert_eq!(state.tabs.modified_count(), 1);
    }

    #[test]
    fn close_tab_without_edits_closes_immediately() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a", "b"]);

        request_close_tab(&mut state, &config);

        assert_eq!(state.tabs.len(), 1);
        assert!(!state.unsaved_modal.is_visible());
    }

    #[test]
    fn close_tab_ignores_edits_in_other_tabs() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a", "b"]);
        state.tabs.prev();
        edit_active(&mut state, "draft");
        state.tabs.next();

        request_close_tab(&mut state, &config);

        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.tabs.modified_count(), 1);
    }

    #[test]
    fn close_dirty_tab_asks_then_discards() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a", "b"]);
        edit_active(&mut state, "draft");

        request_close_tab(&mut state, &config);
        assert_eq!(state.tabs.len(), 2);
        assert!(state.unsaved_modal.is_visible());

        resolve_unsaved(&mut state, &config, unsaved_modal::Message::Discard);

        assert_eq!(state.tabs.len(), 1);
        assert!(state.is_running);
        assert_eq!(fs::read_to_string(dir.path().join("b.md")).unwrap(), "");
    }

    #[test]
    fn close_dirty_tab_saves_only_that_tab() {
        let config = Config::default();
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a", "b"]);
        state.tabs.prev();
        edit_active(&mut state, "other");
        state.tabs.next();
        edit_active(&mut state, "draft");
        request_close_tab(&mut state, &config);

        resolve_unsaved(&mut state, &config, unsaved_modal::Message::Save);

        assert_eq!(state.tabs.len(), 1);
        assert!(state.is_running);
        assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "");
        assert_eq!(
            fs::read_to_string(dir.path().join("b.md")).unwrap(),
            "draft"
        );
        assert_eq!(state.tabs.modified_count(), 1);
    }

    #[test]
    fn modal_swallows_global_bindings() {
        let mut config = Config::default();
        config
            .global
            .merge_key_bindings([("q".to_string(), Message::Quit)].into());
        let dir = tempfile::tempdir().unwrap();
        let mut state = state_with_notes(&config, &dir, &["a"]);
        edit_active(&mut state, "draft");
        assert_eq!(
            press(&config, &mut state, KeyCode::Char('q')),
            Some(Message::Quit)
        );
        request_quit(&mut state);

        assert_eq!(press(&config, &mut state, KeyCode::Char('q')), None);
        assert_eq!(
            press(&config, &mut state, KeyCode::Char('d')),
            Some(Message::UnsavedModal(unsaved_modal::Message::Discard))
        );
    }
}

#[cfg(test)]
mod ux_tests {
    use std::sync::{Arc, Mutex};

    use ratatui::{
        backend::CrosstermBackend,
        crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
        layout::Rect,
        Terminal, TerminalOptions, Viewport,
    };
    use tempfile::TempDir;

    use super::*;

    fn raw_terminal() -> DefaultTerminal {
        Terminal::with_options(
            CrosstermBackend::new(std::io::stdout()),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 120, 40)),
            },
        )
        .unwrap()
    }

    fn terminal() -> Arc<Mutex<DefaultTerminal>> {
        Arc::new(Mutex::new(raw_terminal()))
    }

    /// A vault on disk with `a.md`, `b.md`, `dir/c.md`, and the app state
    /// pointing at it with the explorer focused.
    fn vault_state(dir: &TempDir) -> AppState<'static> {
        fs::write(dir.path().join("a.md"), "links to [[b]] here\n").unwrap();
        fs::write(dir.path().join("b.md"), "# B\nbody\n").unwrap();
        fs::create_dir(dir.path().join("dir")).unwrap();
        fs::write(dir.path().join("dir/c.md"), "see [[B|alias]]\n").unwrap();
        let vault = Vault {
            name: "v".into(),
            path: dir.path().to_path_buf(),
            ..Default::default()
        };
        let mut state = AppState {
            is_running: true,
            explorer: ExplorerState::new("v", vault.entries(), &Symbols::unicode()),
            vault,
            active_pane: ActivePane::Explorer,
            screen_size: Size::new(120, 40),
            ..Default::default()
        };
        state.explorer.set_active(true);
        state
    }

    fn run<'a>(config: &Config, state: &mut AppState<'a>, message: Message<'a>) {
        let terminal = terminal();
        let mut next = Some(message);
        while next.is_some() {
            next = App::update(&terminal, config, state, next);
        }
    }

    fn render(config: &Config<'static>, state: &mut AppState<'static>) -> Buffer {
        // Rendering records click regions; mirror App::render without images.
        let app_state = state.clone();
        let app = App::new(
            app_state,
            config.clone(),
            raw_terminal(),
            ratatui_image::picker::Picker::halfblocks(),
        );
        let area = Rect::new(0, 0, 120, 40);
        let mut buffer = Buffer::empty(area);
        app.render_main(area, &mut buffer, state);
        buffer
    }

    /// The screen cell where `text` is drawn inside `area`.
    fn drawn_at(buffer: &Buffer, area: Rect, text: &str) -> (u16, u16) {
        for row in area.y..area.bottom() {
            let line: String = (area.x..area.right())
                .map(|col| buffer[(col, row)].symbol().to_string())
                .collect();
            if let Some(byte) = line.find(text) {
                return (area.x + line[..byte].chars().count() as u16, row);
            }
        }
        panic!("{text:?} is not drawn");
    }

    fn select_path(state: &mut AppState, path: &Path) {
        let index = state
            .explorer
            .flat_items
            .iter()
            .position(|(item, _)| item.path() == path)
            .unwrap();
        state.explorer.list_state.select(Some(index));
    }

    #[test]
    fn enter_on_a_note_opens_it_and_moves_focus_into_the_note() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        select_path(&mut state, &dir.path().join("a.md"));
        run(
            &config,
            &mut state,
            Message::Explorer(explorer::Message::Enter),
        );
        assert_eq!(state.active_pane, ActivePane::NoteEditor);
        assert_eq!(state.tabs.active_note().unwrap().name(), "a");
    }

    #[test]
    fn delete_asks_first_and_only_y_moves_the_note_to_trash() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        let note = dir.path().join("a.md");
        select_path(&mut state, &note);
        run(&config, &mut state, Message::RequestDelete);
        assert!(state.confirm.visible, "a confirmation must come first");
        assert!(note.exists());

        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(App::handle_key_event(&config, &mut state, x), None);
        let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        let message = App::handle_key_event(&config, &mut state, y);
        run(&config, &mut state, message.unwrap());

        assert!(!note.exists());
        assert!(dir.path().join(".trash/a.md").exists());
    }

    #[test]
    fn deleting_an_open_note_closes_its_tab() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        let note = dir.path().join("a.md");
        run(&config, &mut state, Message::OpenNote(note.clone()));
        assert_eq!(state.tabs.len(), 1);
        run(&config, &mut state, Message::DeleteEntry(note));
        assert_eq!(state.tabs.len(), 0);
    }

    #[test]
    fn move_puts_the_note_in_the_folder_and_keeps_its_tab_pointing_at_it() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        let from = dir.path().join("a.md");
        run(&config, &mut state, Message::OpenNote(from.clone()));
        run(
            &config,
            &mut state,
            Message::MoveEntry {
                from: from.clone(),
                to_dir: dir.path().join("dir"),
            },
        );
        let to = dir.path().join("dir/a.md");
        assert!(to.exists() && !from.exists());
        assert_eq!(state.tabs.active_note().unwrap().path(), to);
    }

    #[test]
    fn move_refuses_to_overwrite_a_same_named_file() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        fs::write(dir.path().join("dir/a.md"), "other").unwrap();
        run(
            &config,
            &mut state,
            Message::MoveEntry {
                from: dir.path().join("a.md"),
                to_dir: dir.path().join("dir"),
            },
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("dir/a.md")).unwrap(),
            "other"
        );
        assert!(dir.path().join("a.md").exists());
    }

    #[test]
    fn back_and_forward_walk_visited_notes() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        run(&config, &mut state, Message::OpenNote(a.clone()));
        run(&config, &mut state, Message::OpenNote(b.clone()));
        run(&config, &mut state, Message::HistoryBack);
        assert_eq!(state.tabs.active_note().unwrap().path(), a);
        run(&config, &mut state, Message::HistoryForward);
        assert_eq!(state.tabs.active_note().unwrap().path(), b);
        run(&config, &mut state, Message::HistoryBack);
        assert_eq!(state.tabs.active_note().unwrap().path(), a);
    }

    #[test]
    fn backlinks_find_plain_and_aliased_wikilinks_but_not_the_note_itself() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("b.md")),
        );
        run(&config, &mut state, Message::OpenBacklinks);
        let mut names: Vec<String> = state
            .picker
            .visible_items()
            .map(|item| item.label.clone())
            .collect();
        names.sort();
        assert_eq!(names, ["a", "c"]);
    }

    #[test]
    fn switcher_lists_every_note_and_opens_the_chosen_one() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(&config, &mut state, Message::OpenSwitcher);
        assert_eq!(state.picker.visible_items().count(), 3);
        run(
            &config,
            &mut state,
            Message::Picker(picker::Message::Char('c')),
        );
        run(
            &config,
            &mut state,
            Message::Picker(picker::Message::Accept),
        );
        assert_eq!(state.tabs.active_note().unwrap().name(), "c");
        assert_eq!(state.active_pane, ActivePane::NoteEditor);
    }

    #[test]
    fn new_note_prompt_creates_the_note_in_the_selected_folder() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        select_path(&mut state, &dir.path().join("dir"));
        run(&config, &mut state, Message::NewNotePrompt);
        assert_eq!(state.active_component(), ActivePane::Input);
        run(&config, &mut state, Message::Paste("議事録".into()));
        run(&config, &mut state, Message::Input(input::Message::Accept));
        let created = dir.path().join("dir/議事録.md");
        assert!(created.exists());
        assert_eq!(state.tabs.active_note().unwrap().path(), created);
    }

    #[test]
    fn one_esc_closes_the_name_prompt_without_creating_anything() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(&config, &mut state, Message::NewNotePrompt);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let message = App::handle_key_event(&config, &mut state, esc).unwrap();
        run(&config, &mut state, message);
        assert_ne!(state.active_component(), ActivePane::Input);
    }

    #[test]
    fn palette_runs_the_chosen_action_through_the_same_message() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(&config, &mut state, Message::OpenPalette);
        assert!(state.picker.visible);
        let wanted = state
            .picker
            .visible_items()
            .position(|item| item.message == Message::OpenSwitcher)
            .unwrap();
        for _ in 0..wanted {
            run(&config, &mut state, Message::Picker(picker::Message::Down));
        }
        run(
            &config,
            &mut state,
            Message::Picker(picker::Message::Accept),
        );
        assert!(state.picker.visible);
        assert_eq!(
            state.picker.visible_items().count(),
            3,
            "switcher is now open"
        );
    }

    #[test]
    fn palette_hides_item_actions_when_nothing_is_selected() {
        let config = Config::default();
        let items = actions::palette(
            &config,
            actions::PaletteContext {
                has_note: false,
                explorer_item: None,
                editing: false,
            },
        );
        assert!(items
            .iter()
            .all(|item| item.message != Message::RequestDelete));
        assert!(items
            .iter()
            .all(|item| item.message != Message::OpenBacklinks));
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Message<'static> {
        Message::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn hover_keeps_keyboard_target_and_paints_only_the_hit_row() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(&config, &mut state, Message::OpenSwitcher);
        render(&config, &mut state);
        let a = state.picker.list_area;
        let initial = state.picker.selected_item().unwrap().message.clone();
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Moved, a.x + 1, a.y + 1),
        );
        let buf = render(&config, &mut state);
        assert!(buf[(a.x + 1, a.y + 1)]
            .modifier
            .contains(ratatui::style::Modifier::UNDERLINED));
        assert_eq!(state.picker.selected_item().unwrap().message, initial);
        let target = state.picker.visible_items().nth(1).unwrap().message.clone();
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), a.x + 1, a.y + 1),
        );
        assert_eq!(
            Message::OpenNote(state.tabs.active_note().unwrap().path().to_owned()),
            target
        );
        assert!(!state.picker.visible);
        render(&config, &mut state);
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), a.x + 1, a.y + 1),
        );
        assert_eq!(state.active_pane, ActivePane::NoteEditor);
    }
    #[test]
    fn scrolling_does_not_move_the_selected_file_or_recentre_on_click() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        for i in 0..120 {
            fs::write(dir.path().join(format!("file{i}.md")), i.to_string()).unwrap();
        }
        state.explorer.refresh_entries(state.vault.entries());
        render(&config, &mut state);
        let a = state.explorer.list_area;
        let selected = state.explorer.list_state.selected();
        for _ in 0..9 {
            run(
                &config,
                &mut state,
                mouse(MouseEventKind::ScrollDown, a.x + 2, a.y + 2),
            );
        }
        render(&config, &mut state);
        assert_eq!(state.explorer.list_state.selected(), selected);
        assert_eq!(
            state.explorer.list_state.offset(),
            9 * wheel_step() as usize
        );
        assert!(state.tabs.is_empty());
        let expected = state.explorer.flat_items[9 * wheel_step() as usize + 2]
            .0
            .path()
            .to_owned();
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), a.x + 1, a.y + 2),
        );
        render(&config, &mut state);
        assert_eq!(
            state.explorer.list_state.offset(),
            9 * wheel_step() as usize
        );
        assert_eq!(state.tabs.active_note().unwrap().path(), expected);
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), a.x + 4, a.y + 2),
        );
        assert_eq!(state.active_pane, ActivePane::NoteEditor);
    }
    #[test]
    fn folder_double_click_only_toggles_once() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        let a = state.explorer.list_area;
        let n = state
            .explorer
            .flat_items
            .iter()
            .position(|(i, _)| i.is_dir())
            .unwrap();
        for _ in 0..2 {
            run(
                &config,
                &mut state,
                mouse(
                    MouseEventKind::Down(MouseButton::Left),
                    a.x + 1,
                    a.y + n as u16,
                ),
            );
            render(&config, &mut state);
        }
        assert_eq!(state.explorer.flat_items.len(), 4);
    }
    #[test]
    fn click_inside_name_field_keeps_the_prompt_open() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        run(&config, &mut state, Message::NewNotePrompt);
        run(&config, &mut state, Message::Paste("東京".into()));
        render(&config, &mut state);
        let a = state.input_modal.panel;
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), a.x + 4, a.y + 1),
        );
        render(&config, &mut state);
        assert_eq!(state.active_component(), ActivePane::Input);
        assert_eq!(state.input_modal.terminal_cursor.unwrap().x, a.x + 4);
    }
    #[test]
    fn header_arrows_navigate_back_and_forward() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        for name in ["a.md", "b.md"] {
            run(
                &config,
                &mut state,
                Message::OpenNote(dir.path().join(name)),
            );
        }
        for (dx, name) in [(1, "a"), (5, "b")] {
            render(&config, &mut state);
            let h = state.regions.header;
            run(
                &config,
                &mut state,
                mouse(MouseEventKind::Down(MouseButton::Left), h.x + dx, h.y),
            );
            assert_eq!(state.tabs.active_note().unwrap().name(), name);
        }
    }
    #[test]
    fn dragging_from_a_link_does_not_navigate() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("a.md")),
        );
        let buffer = render(&config, &mut state);
        let area = state.tabs.active_editor().unwrap().text_area;
        let (x, y) = drawn_at(&buffer, area, "to b here");
        for (kind, dx) in [
            (MouseEventKind::Down(MouseButton::Left), 3),
            (MouseEventKind::Drag(MouseButton::Left), 7),
            (MouseEventKind::Up(MouseButton::Left), 7),
        ] {
            run(&config, &mut state, mouse(kind, x + dx, y));
        }
        assert_eq!(state.tabs.active_note().unwrap().name(), "a");
        assert!(state.tabs.active_editor().unwrap().is_selecting());
    }
    #[test]
    fn clicking_an_explorer_row_previews_and_double_click_opens() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        let list = state.explorer.list_area;
        let row_of = |state: &AppState, name: &str| {
            let index = state
                .explorer
                .flat_items
                .iter()
                .position(|(item, _)| item.path().ends_with(name))
                .unwrap();
            list.y + (index - state.explorer.list_state.offset()) as u16
        };
        let y = row_of(&state, "b.md");
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), list.x + 3, y),
        );
        assert_eq!(state.tabs.active_note().unwrap().name(), "b");
        assert_eq!(
            state.active_pane,
            ActivePane::Explorer,
            "single click keeps focus in the tree"
        );
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), list.x + 3, y),
        );
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), list.x + 3, y),
        );
        assert_eq!(state.active_pane, ActivePane::NoteEditor);
    }

    #[test]
    fn right_click_selects_the_row_before_opening_its_menu() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        let list = state.explorer.list_area;
        let index = state
            .explorer
            .flat_items
            .iter()
            .position(|(item, _)| item.path().ends_with("b.md"))
            .unwrap();
        let y = list.y + (index - state.explorer.list_state.offset()) as u16;
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Right), list.x + 3, y),
        );
        assert!(state.picker.visible);
        assert!(state
            .explorer
            .current_item()
            .unwrap()
            .path()
            .ends_with("b.md"));
        assert!(state
            .picker
            .visible_items()
            .any(|item| item.message == Message::RequestDelete));
    }

    #[test]
    fn dragging_the_explorer_edge_resizes_it() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        let edge = state.regions.explorer.unwrap().right() - 1;
        let y = state.regions.content.y + 5;
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), edge, y),
        );
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), edge + 10, y),
        );
        assert_eq!(
            state.pane_widths.explorer,
            edge + 10 - state.regions.content.x + 1
        );
        state.mouse.drag = None;
    }

    #[test]
    fn click_recent_shortcut() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        let r = state.regions.shortcuts[0].0;
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), r.x + 1, r.y),
        );
        assert!(state.picker.visible);
        assert_eq!(state.picker.visible_items().count(), 0);
    }
    #[test]
    fn desk_search_favorites_feeds_and_focus() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        let folder = dir.path().join("inbox/k7");
        fs::create_dir_all(&folder).unwrap();
        let note = folder.join("東京.md");
        fs::write(&note, "営業の確認事項").unwrap();
        state.explorer.refresh_entries(state.vault.entries());
        run(&config, &mut state, Message::Desk(desk::View::Unread));
        assert_eq!(state.picker.visible_items().count(), 1);
        run(
            &config,
            &mut state,
            Message::Picker(picker::Message::Accept),
        );
        run(&config, &mut state, Message::Star);
        run(&config, &mut state, Message::Desk(desk::View::Stars));
        assert_eq!(state.picker.visible_items().count(), 1);
        state.picker.close();
        run(&config, &mut state, Message::Desk(desk::View::Unread));
        assert_eq!(state.picker.visible_items().count(), 0);
        state.picker.close();
        run(&config, &mut state, Message::MarkUnread);
        run(&config, &mut state, Message::Desk(desk::View::Unread));
        assert_eq!(state.picker.visible_items().count(), 1);
        state.picker.close();
        run(&config, &mut state, Message::OpenSwitcher);
        run(&config, &mut state, Message::Paste("確認事項".into()));
        for _ in 0..100 {
            desk::poll(&mut state);
            if state.worker.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            state.picker.selected_item().unwrap().message,
            Message::OpenNote(note)
        );
        state.picker.close();
        let original = state.explorer.visibility;
        run(&config, &mut state, Message::Zen);
        assert_eq!(state.explorer.visibility, Visibility::Hidden);
        run(&config, &mut state, Message::Zen);
        assert_eq!(state.explorer.visibility, original);
    }

    #[test]
    fn both_sidebars_leave_half_the_window_for_reading() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        state.pane_widths.explorer = 89;
        state.outline.open();
        render(&config, &mut state);
        assert!(state.regions.note.width * 2 >= state.regions.content.width);
        assert_eq!(state.hints[1].message, Message::OpenSwitcher);
        assert_eq!(
            state.hints[2].message,
            Message::Search(search::Message::Toggle)
        );
    }

    #[test]
    fn clicking_a_status_hint_runs_its_action() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        render(&config, &mut state);
        let index = state
            .hints
            .iter()
            .position(|hint| hint.message == Message::OpenSwitcher)
            .expect("explorer shows the switcher hint");
        let area = state.regions.hints[index];
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), area.x + 1, area.y),
        );
        assert!(state.picker.visible);
    }

    #[test]
    fn clicking_outside_a_menu_closes_it_without_running_anything() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(&config, &mut state, Message::OpenPalette);
        render(&config, &mut state);
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), 0, 39),
        );
        assert!(!state.picker.visible);
        assert!(!state.confirm.visible);
    }

    /// Opens `name` in a 120x40 frame and returns the note's text area.
    fn open_and_render(
        config: &Config<'static>,
        state: &mut AppState<'static>,
        dir: &TempDir,
        name: &str,
    ) -> Rect {
        run(config, state, Message::OpenNote(dir.path().join(name)));
        render(config, state);
        state.tabs.active_editor().unwrap().text_area
    }

    #[test]
    fn clicking_a_link_in_reading_view_opens_its_note() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("a.md")),
        );
        let buffer = render(&config, &mut state);
        let area = state.tabs.active_editor().unwrap().text_area;
        let (col, row) = drawn_at(&buffer, area, "to b here");
        let col = col + 3;
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), col, row),
        );
        assert_eq!(state.tabs.active_note().unwrap().name(), "a");
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), col, row),
        );
        assert_eq!(state.tabs.active_note().unwrap().name(), "b");
    }

    #[test]
    fn dragging_in_the_editor_selects_text_and_paste_replaces_it() {
        let dir = TempDir::new().unwrap();
        let config = Config {
            experimental_editor: true,
            ..Config::default()
        };
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("b.md")),
        );
        run(
            &config,
            &mut state,
            Message::NoteEditor(note_editor::Message::EditView),
        );
        let buffer = render(&config, &mut state);
        let area = state.tabs.active_editor().unwrap().text_area;
        let (col, row) = drawn_at(&buffer, area, "body");
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Left), col, row),
        );
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), col + 4, row),
        );
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), col + 4, row),
        );
        assert_eq!(
            state
                .tabs
                .active_editor()
                .unwrap()
                .selected_text()
                .as_deref(),
            Some("body")
        );
        run(&config, &mut state, Message::Paste("本文".into()));
        assert!(state
            .tabs
            .active_editor()
            .unwrap()
            .live_content()
            .contains("本文"));
        assert!(!state
            .tabs
            .active_editor()
            .unwrap()
            .live_content()
            .contains("body"));
    }

    #[test]
    fn wheel_over_the_note_scrolls_it_not_the_file_list() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let long: String = (0..200).map(|i| format!("line {i}\n")).collect();
        fs::write(dir.path().join("long.md"), long).unwrap();
        let mut state = vault_state(&dir);
        state.explorer = ExplorerState::new("v", state.vault.entries(), &Symbols::unicode());
        let area = open_and_render(&config, &mut state, &dir, "long.md");
        let selected_before = state.explorer.list_state.selected();
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::ScrollDown, area.x + 2, area.y + 2),
        );
        render(&config, &mut state);
        let editor = state.tabs.active_editor().unwrap();
        assert!(editor.viewport().top() > 0, "the note scrolled");
        assert_eq!(state.explorer.list_state.selected(), selected_before);
    }

    #[test]
    fn opening_notes_one_after_another_reuses_the_tab() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        for name in ["a.md", "b.md", "dir/c.md", "a.md"] {
            run(
                &config,
                &mut state,
                Message::OpenNote(dir.path().join(name)),
            );
        }
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.tabs.active_note().unwrap().name(), "a");
    }

    #[test]
    fn following_links_reuses_the_tab_and_back_still_works() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("a.md")),
        );
        run(
            &config,
            &mut state,
            Message::FollowLink(note_editor::LinkTarget::Wikilink("b".into())),
        );
        assert_eq!(state.tabs.len(), 1);
        run(&config, &mut state, Message::HistoryBack);
        assert_eq!(state.tabs.active_note().unwrap().name(), "a");
    }

    #[test]
    fn open_in_new_tab_adds_a_tab_only_when_asked() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("a.md")),
        );
        run(
            &config,
            &mut state,
            Message::InNewTab(Box::new(Message::OpenNote(dir.path().join("b.md")))),
        );
        assert_eq!(state.tabs.len(), 2);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("dir/c.md")),
        );
        assert_eq!(state.tabs.len(), 2, "the flag is used up by one open");
    }

    #[test]
    fn unsaved_edits_keep_their_tab_when_autosave_is_off() {
        let dir = TempDir::new().unwrap();
        let config = Config {
            autosave: false,
            ..Config::default()
        };
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("a.md")),
        );
        state
            .tabs
            .active_editor_mut()
            .unwrap()
            .splice(0..0, "draft ");
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("b.md")),
        );
        assert_eq!(state.tabs.len(), 2);
        assert_eq!(state.tabs.modified_count(), 1);
    }

    #[test]
    fn close_other_tabs_keeps_only_the_active_one() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        for name in ["a.md", "b.md", "dir/c.md"] {
            run(
                &config,
                &mut state,
                Message::InNewTab(Box::new(Message::OpenNote(dir.path().join(name)))),
            );
        }
        assert_eq!(state.tabs.len(), 3);
        run(&config, &mut state, Message::CloseOtherTabs);
        assert_eq!(state.tabs.len(), 1);
        assert_eq!(state.tabs.active_note().unwrap().name(), "c");
    }

    #[test]
    fn middle_click_on_a_note_row_opens_it_in_a_new_tab() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        run(
            &config,
            &mut state,
            Message::OpenNote(dir.path().join("a.md")),
        );
        run(
            &config,
            &mut state,
            Message::FocusPane(ActivePane::Explorer),
        );
        render(&config, &mut state);
        let list = state.explorer.list_area;
        let index = state
            .explorer
            .flat_items
            .iter()
            .position(|(item, _)| item.path().ends_with("b.md"))
            .unwrap();
        let y = list.y + (index - state.explorer.list_state.offset()) as u16;
        run(
            &config,
            &mut state,
            mouse(MouseEventKind::Down(MouseButton::Middle), list.x + 3, y),
        );
        assert_eq!(state.tabs.len(), 2);
        assert_eq!(state.tabs.active_note().unwrap().name(), "b");
    }

    #[test]
    fn paste_outside_a_text_field_is_ignored() {
        let dir = TempDir::new().unwrap();
        let config = Config::default();
        let mut state = vault_state(&dir);
        // "d" would trigger delete if pasted text were replayed as key presses.
        run(&config, &mut state, Message::Paste("dy".into()));
        assert!(!state.confirm.visible);
        assert!(dir.path().join("a.md").exists());
    }
}
