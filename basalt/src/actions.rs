//! What the user can do right now: the key hints in the status bar, the
//! command palette entries and the right-click menus are all built here, from
//! the same messages the key bindings send, so a hint, a palette entry and a
//! key press can never disagree about what an action does.

use std::path::{Path, PathBuf};

use crate::{
    app::{ActivePane, Message},
    config::{Config, ConfigSection},
    explorer::{self, Item},
    note_editor::{self, state::View},
    outline,
    picker::PickerItem,
};

/// One clickable hint in the status bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Hint<'a> {
    pub key: String,
    pub label: &'static str,
    pub message: Message<'a>,
}

/// What the focused pane is showing, as far as the available actions care.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Context {
    Explorer { has_item: bool },
    Read,
    Edit,
    Outline,
    Input,
    Picker,
    Confirm,
    Other,
}

fn hint<'a>(
    sections: &[&ConfigSection<'_>],
    fallback: &str,
    label: &'static str,
    message: Message<'a>,
) -> Hint<'a> {
    let key = sections
        .iter()
        .find_map(|section| section.key_for_preferring(&message, fallback))
        .unwrap_or_else(|| fallback.to_string());
    Hint {
        key,
        label,
        message,
    }
}

pub fn hints<'a>(config: &Config<'_>, context: Context) -> Vec<Hint<'a>> {
    let global = &config.global;
    let explorer = &config.explorer;
    let editor = &config.note_editor;
    let read = &config.note_editor_read;
    let palette = hint(&[global], ":", "コマンド", Message::OpenPalette);
    let switcher = hint(&[global], "^P", "ノートへ", Message::OpenSwitcher);
    let search = hint(
        &[global],
        "/",
        "全文検索",
        Message::Search(crate::search::Message::Toggle),
    );
    let help = hint(
        &[global],
        "?",
        "ヘルプ",
        Message::HelpModal(crate::help_modal::Message::Toggle),
    );
    match context {
        Context::Explorer { has_item } => {
            let mut hints = vec![
                hint(
                    &[explorer],
                    "↵",
                    "開く",
                    Message::Explorer(explorer::Message::Enter),
                ),
                switcher,
                search,
                Hint {
                    key: "^R".into(),
                    label: "最近",
                    message: Message::Desk(crate::app::desk::View::Recent),
                },
                Hint {
                    key: "^J".into(),
                    label: "未読",
                    message: Message::Desk(crate::app::desk::View::Unread),
                },
                Hint {
                    key: ":".into(),
                    label: "操作",
                    message: Message::OpenPalette,
                },
                hint(&[explorer], "n", "新規", Message::NewNotePrompt),
            ];
            if has_item {
                hints.extend([
                    hint(
                        &[explorer],
                        "r",
                        "改名",
                        Message::Explorer(explorer::Message::ToggleInputRename),
                    ),
                    hint(&[explorer], "m", "移動", Message::OpenMovePicker),
                    hint(&[explorer], "d", "削除", Message::RequestDelete),
                ]);
            }
            hints.push(help);
            hints.push(hint(&[global], "q", "終了", Message::Quit));
            hints
        }
        Context::Read => {
            let mut hints = vec![];
            if config.experimental_editor {
                hints.push(hint(
                    &[read, editor],
                    "i",
                    "編集",
                    Message::NoteEditor(note_editor::Message::EditView),
                ));
            }
            hints.extend([
                switcher,
                search,
                hint(&[read, global], "⌫", "戻る", Message::HistoryBack),
                hint(
                    &[read, editor],
                    "Esc",
                    "一覧",
                    Message::FocusPane(ActivePane::Explorer),
                ),
                hint(
                    &[read, editor],
                    "↵",
                    "リンク",
                    Message::NoteEditor(note_editor::Message::FollowLink),
                ),
                Hint {
                    key: "^G".into(),
                    label: "お気に入り",
                    message: Message::Star,
                },
                hint(&[read, global], "b", "被リンク", Message::OpenBacklinks),
                hint(&[global], "^W", "タブを閉じる", Message::CloseTab),
                palette,
                help,
            ]);
            hints
        }
        Context::Edit => vec![
            hint(
                &[editor],
                "^S",
                "保存",
                Message::NoteEditor(note_editor::Message::Save),
            ),
            hint(
                &[],
                "Esc",
                "閲覧へ",
                Message::NoteEditor(note_editor::Message::Exit),
            ),
            Hint {
                key: "^Z/^Y".into(),
                label: "元に戻す/やり直し",
                message: Message::NoteEditor(note_editor::Message::Undo),
            },
            Hint {
                key: "^C/^X/^V".into(),
                label: "コピー/切取/貼付",
                message: Message::NoteEditor(note_editor::Message::Copy),
            },
            Hint {
                key: "S-矢印".into(),
                label: "選択",
                message: Message::Batch(vec![]),
            },
            Hint {
                key: "[[".into(),
                label: "リンク補完",
                message: Message::Batch(vec![]),
            },
        ],
        Context::Outline => vec![
            hint(
                &[&config.outline],
                "g",
                "見出しへ",
                Message::Outline(outline::Message::Select),
            ),
            hint(
                &[&config.outline],
                "↵",
                "開閉",
                Message::Outline(outline::Message::Expand),
            ),
            hint(
                &[&config.outline],
                "Esc",
                "本文へ",
                Message::FocusPane(ActivePane::NoteEditor),
            ),
            palette,
            help,
        ],
        Context::Input => vec![
            Hint {
                key: "↵".into(),
                label: "決定",
                message: Message::Input(crate::input::Message::Accept),
            },
            Hint {
                key: "Esc".into(),
                label: "中止",
                message: Message::Input(crate::input::Message::Cancel),
            },
        ],
        Context::Picker => vec![
            Hint {
                key: "↵".into(),
                label: "実行",
                message: Message::Picker(crate::picker::Message::Accept),
            },
            Hint {
                key: "↑↓".into(),
                label: "選ぶ",
                message: Message::Picker(crate::picker::Message::Down),
            },
            Hint {
                key: "Esc".into(),
                label: "閉じる",
                message: Message::Picker(crate::picker::Message::Close),
            },
        ],
        Context::Confirm => vec![
            Hint {
                key: "y".into(),
                label: "実行",
                message: Message::Confirm(crate::confirm_modal::Message::Confirm),
            },
            Hint {
                key: "n/Esc".into(),
                label: "中止",
                message: Message::Confirm(crate::confirm_modal::Message::Cancel),
            },
        ],
        Context::Other => vec![palette, help],
    }
}

/// Which pane-level context the editor is in.
pub fn editor_context(view: Option<&View>) -> Context {
    match view {
        Some(View::Edit(_)) => Context::Edit,
        _ => Context::Read,
    }
}

pub struct PaletteContext<'p> {
    pub has_note: bool,
    pub explorer_item: Option<&'p Item>,
    pub editing: bool,
}

fn entry<'a>(
    config: &Config<'_>,
    label: &str,
    detail: &str,
    message: Message<'a>,
) -> PickerItem<'a> {
    let sections = [
        &config.global,
        &config.explorer,
        &config.note_editor_read,
        &config.note_editor,
        &config.outline,
    ];
    let key = sections
        .iter()
        .find_map(|section| section.key_for(&message))
        .unwrap_or_default();
    PickerItem::new(label, message).detail(detail).key(key)
}

/// Every action that makes sense right now. Actions that cannot run in the
/// current state are left out instead of shown disabled, so whatever is listed
/// works when chosen.
pub fn palette<'a>(config: &Config<'_>, context: PaletteContext<'_>) -> Vec<PickerItem<'a>> {
    let mut items = vec![
        entry(
            config,
            "ノートを開く",
            "名前であいまい検索",
            Message::OpenSwitcher,
        ),
        entry(
            config,
            "全文検索",
            "vault 全体の本文",
            Message::Search(crate::search::Message::Toggle),
        ),
        entry(
            config,
            "新規ノート",
            "名前を付けて作成",
            Message::NewNotePrompt,
        ),
        entry(config, "新規フォルダ", "", Message::CreateUntitledFolder),
    ];
    if context.explorer_item.is_some() {
        items.extend([
            entry(
                config,
                "名前を変更",
                "選択中の項目",
                Message::Explorer(explorer::Message::ToggleInputRename),
            ),
            entry(
                config,
                "別のフォルダへ移動",
                "選択中の項目",
                Message::OpenMovePicker,
            ),
            entry(
                config,
                "削除（.trash へ）",
                "選択中の項目",
                Message::RequestDelete,
            ),
        ]);
    }
    if context.has_note {
        if config.experimental_editor {
            let (label, message) = if context.editing {
                (
                    "閲覧に戻る",
                    Message::NoteEditor(note_editor::Message::Exit),
                )
            } else {
                (
                    "このノートを編集",
                    Message::NoteEditor(note_editor::Message::EditView),
                )
            };
            items.push(entry(config, label, "", message));
            items.push(entry(
                config,
                "保存",
                "",
                Message::NoteEditor(note_editor::Message::Save),
            ));
        }
        items.extend([
            entry(
                config,
                "被リンクを表示",
                "このノートへのリンク",
                Message::OpenBacklinks,
            ),
            entry(config, "ノートのパスをコピー", "", Message::CopyNotePath),
            entry(config, "前のノートへ戻る", "", Message::HistoryBack),
            entry(config, "次のノートへ進む", "", Message::HistoryForward),
            entry(config, "次のタブ", "", Message::TabNext),
            entry(config, "前のタブ", "", Message::TabPrevious),
            entry(config, "タブを閉じる", "", Message::CloseTab),
            entry(
                config,
                "他のタブをすべて閉じる",
                "",
                Message::CloseOtherTabs,
            ),
        ]);
    }
    items.extend([
        entry(
            config,
            "ファイル一覧の表示切替",
            "",
            Message::Explorer(explorer::Message::Toggle),
        ),
        entry(
            config,
            "アウトラインの表示切替",
            "",
            Message::Outline(outline::Message::Toggle),
        ),
        entry(
            config,
            "並び順を切替",
            "A→Z / Z→A",
            Message::Explorer(explorer::Message::Sort),
        ),
        entry(
            config,
            "テーマを選ぶ",
            "",
            Message::ThemeSelectorModal(crate::theme_selector_modal::Message::Toggle),
        ),
        entry(
            config,
            "vault を切替",
            "",
            Message::VaultSelectorModal(crate::vault_selector_modal::Message::Toggle),
        ),
        entry(
            config,
            "ヘルプ",
            "",
            Message::HelpModal(crate::help_modal::Message::Toggle),
        ),
        entry(
            config,
            "デバッグログ",
            "",
            Message::DebugLog(crate::debug_log::Message::Toggle),
        ),
    ]);
    // User-defined spawn/exec bindings (open in Obsidian, $EDITOR, …) become
    // palette entries too, labelled by the command they run.
    for message in config.global.key_bindings.values() {
        let (label, owned) = match message {
            Message::Spawn(command) if context.has_note => {
                (command.clone(), Message::Spawn(command.clone()))
            }
            Message::Exec(command) if context.has_note => {
                (command.clone(), Message::Exec(command.clone()))
            }
            _ => continue,
        };
        items.push(entry(config, "外部コマンド", &label, owned));
    }
    items.push(entry(config, "終了", "", Message::Quit));
    items
}

/// Right-click menu for an explorer row (the row is selected first).
pub fn explorer_menu<'a>(config: &Config<'_>, item: &Item) -> Vec<PickerItem<'a>> {
    let mut items = match item {
        Item::File { .. } => vec![
            entry(
                config,
                "開く",
                "",
                Message::Explorer(explorer::Message::Enter),
            ),
            entry(
                config,
                "新しいタブで開く",
                "",
                Message::InNewTab(Box::new(Message::Explorer(explorer::Message::Enter))),
            ),
        ],
        Item::Directory { .. } => vec![
            entry(
                config,
                "開く / 閉じる",
                "",
                Message::Explorer(explorer::Message::Select),
            ),
            entry(config, "ここに新規ノート", "", Message::NewNotePrompt),
            entry(
                config,
                "ここに新規フォルダ",
                "",
                Message::CreateUntitledFolder,
            ),
        ],
    };
    items.extend([
        entry(
            config,
            "名前を変更",
            "",
            Message::Explorer(explorer::Message::ToggleInputRename),
        ),
        entry(config, "移動", "", Message::OpenMovePicker),
        entry(
            config,
            "パスをコピー",
            "",
            Message::CopyToClipboard(item.path().display().to_string()),
        ),
        entry(config, "削除（.trash へ）", "", Message::RequestDelete),
    ]);
    items
}

/// Right-click menu for the note body.
pub fn editor_menu<'a>(
    config: &Config<'_>,
    editing: bool,
    link: Option<note_editor::LinkTarget>,
    selection: Option<String>,
) -> Vec<PickerItem<'a>> {
    let mut items = vec![];
    if let Some(link) = link {
        items.push(entry(
            config,
            "リンクを開く",
            "",
            Message::FollowLink(link.clone()),
        ));
        items.push(entry(
            config,
            "リンクを新しいタブで開く",
            "",
            Message::InNewTab(Box::new(Message::FollowLink(link))),
        ));
    }
    if let Some(text) = selection {
        items.push(entry(config, "コピー", "", Message::CopyToClipboard(text)));
    }
    if editing {
        items.extend([
            entry(
                config,
                "切り取り",
                "^X",
                Message::NoteEditor(note_editor::Message::Cut),
            ),
            entry(
                config,
                "貼り付け",
                "^V",
                Message::NoteEditor(note_editor::Message::PasteClipboard),
            ),
            entry(
                config,
                "すべて選択",
                "^L",
                Message::NoteEditor(note_editor::Message::SelectAll),
            ),
            entry(
                config,
                "元に戻す",
                "^Z",
                Message::NoteEditor(note_editor::Message::Undo),
            ),
            entry(
                config,
                "保存",
                "^S",
                Message::NoteEditor(note_editor::Message::Save),
            ),
            entry(
                config,
                "閲覧に戻る",
                "Esc",
                Message::NoteEditor(note_editor::Message::Exit),
            ),
        ]);
    } else if config.experimental_editor {
        items.push(entry(
            config,
            "編集",
            "",
            Message::NoteEditor(note_editor::Message::EditView),
        ));
    }
    items.extend([
        entry(config, "被リンクを表示", "", Message::OpenBacklinks),
        entry(config, "ノートのパスをコピー", "", Message::CopyNotePath),
    ]);
    items
}

/// Folders a note or folder can move into: the vault root and every folder,
/// minus where it already is and (for a folder) itself and its descendants.
pub fn move_targets<'a>(
    vault_root: &Path,
    vault_name: &str,
    directories: Vec<PathBuf>,
    source: &Path,
) -> Vec<PickerItem<'a>> {
    let current_parent = source.parent().map(Path::to_path_buf);
    std::iter::once(vault_root.to_path_buf())
        .chain(directories)
        .filter(|dir| !dir.starts_with(source))
        .filter(|dir| Some(dir) != current_parent.as_ref())
        .map(|dir| {
            let relative = dir
                .strip_prefix(vault_root)
                .ok()
                .map(|path| path.display().to_string())
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| format!("{vault_name}（ルート）"));
            PickerItem::new(
                relative,
                Message::MoveEntry {
                    from: source.to_path_buf(),
                    to_dir: dir,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_targets_exclude_the_source_folder_its_children_and_current_parent() {
        let root = Path::new("/v");
        let dirs = vec![
            PathBuf::from("/v/a"),
            PathBuf::from("/v/a/b"),
            PathBuf::from("/v/c"),
        ];
        let labels: Vec<String> = move_targets(root, "v", dirs, Path::new("/v/a"))
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(labels, ["c"], "root is the current parent of /v/a");
    }

    #[test]
    fn move_targets_offer_the_vault_root_for_nested_notes() {
        let root = Path::new("/v");
        let labels: Vec<String> = move_targets(
            root,
            "v",
            vec![PathBuf::from("/v/a")],
            Path::new("/v/a/n.md"),
        )
        .into_iter()
        .map(|item| item.label)
        .collect();
        assert_eq!(labels, ["v（ルート）"]);
    }
}
