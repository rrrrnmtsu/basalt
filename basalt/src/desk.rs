use super::*;
use etcetera::{choose_base_strategy, BaseStrategy};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{Hash, Hasher},
    time::UNIX_EPOCH,
};

#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Recent,
    Stars,
    Inbox,
    Unread,
    Projects,
    Group(String),
    Tabs,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Desk {
    stars: BTreeSet<PathBuf>,
    recent: Vec<PathBuf>,
    seen: BTreeMap<PathBuf, u64>,
    folders: BTreeSet<PathBuf>,
    #[serde(skip)]
    file: Option<PathBuf>,
}
fn stamp(p: &Path) -> u64 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}
fn group(path: &Path) -> (bool, String) {
    let mut it = path.parent().unwrap_or(Path::new("")).iter();
    let a = it.next().and_then(|x| x.to_str()).unwrap_or("ルート");
    let b = it.next().and_then(|x| x.to_str());
    let feed = matches!(
        a.to_ascii_lowercase().as_str(),
        "inbox" | "reports" | "hermes" | "sakura"
    );
    if let (Some(name), Some(project)) = (b, it.next().and_then(|x| x.to_str())) {
        if a.eq_ignore_ascii_case("inbox") || matches!(name, "Projects" | "Clients") {
            return (feed, format!("{a}/{name}/{project}"));
        }
    }
    (feed, b.map_or_else(|| a.to_owned(), |x| format!("{a}/{x}")))
}
impl Desk {
    fn save(&self) -> Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(&tmp, toml::to_string(self).map_err(std::io::Error::other)?)?;
        fs::rename(tmp, file)
    }
}
fn persist(state: &mut AppState) {
    if state.desk.save().is_err() {
        state.toasts.push(Toast::warn(
            "閲覧状態を保存できません",
            Duration::from_secs(3),
        ));
    }
}
pub(super) fn load(state: &mut AppState) {
    let root = &state.vault.path;
    if root.as_os_str().is_empty() {
        return;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut h);
    let Ok(base) = choose_base_strategy() else {
        return;
    };
    let file = base
        .config_dir()
        .join(format!("basalt/desk/{:016x}.toml", h.finish()));
    let mut desk = Desk::default();
    if let Ok(raw) = fs::read_to_string(&file) {
        let Ok(saved) = toml::from_str::<Desk>(&raw) else {
            state.toasts.push(Toast::warn(
                "閲覧状態の読み込みに失敗",
                Duration::from_secs(3),
            ));
            state.desk = Desk::default();
            return;
        };
        desk = saved;
    }
    desk.file = Some(file);
    state.explorer.stars = desk.stars.iter().map(|p| root.join(p)).collect();
    let dirs = desk.folders.iter().map(|p| root.join(p)).collect();
    state.explorer.restore_dirs(&dirs);
    state.desk = desk;
}
pub(super) fn flush(state: &mut AppState) {
    if state.desk.file.is_none() {
        return;
    }
    state.desk.folders = state
        .explorer
        .flat_items
        .iter()
        .filter_map(|(item, _)| match item {
            explorer::Item::Directory {
                path,
                expanded: true,
                ..
            } => path
                .strip_prefix(&state.vault.path)
                .ok()
                .map(Path::to_owned),
            _ => None,
        })
        .collect();
    persist(state);
}
pub(super) fn visit(state: &mut AppState) {
    let Some(note) = state.tabs.active_note() else {
        return;
    };
    let path = note.path();
    let Ok(rel) = path.strip_prefix(&state.vault.path) else {
        return;
    };
    if state.vault.path.as_os_str().is_empty() {
        return;
    }
    let d = &mut state.desk;
    d.recent.retain(|x| x != rel);
    d.recent.insert(0, rel.to_owned());
    d.recent.truncate(100);
    if group(rel).0 {
        d.seen.insert(rel.to_owned(), stamp(path));
    }
    persist(state);
}
pub(super) fn toggle(state: &mut AppState, unread: bool) {
    let path = if state.active_pane == ActivePane::Explorer {
        state
            .explorer
            .current_item()
            .filter(|i| !i.is_dir())
            .map(|i| i.path().to_owned())
    } else {
        state.tabs.active_note().map(|n| n.path().to_owned())
    };
    let Some(path) = path else {
        state.toasts.push(Toast::info(
            "ノートを選択してください",
            Duration::from_secs(2),
        ));
        return;
    };
    let Ok(rel) = path.strip_prefix(&state.vault.path) else {
        return;
    };
    let msg = if unread {
        if !group(rel).0 {
            "新着対象のノートを選択してください"
        } else {
            state.desk.seen.remove(rel);
            "未読に戻しました"
        }
    } else if state.desk.stars.remove(rel) {
        state.explorer.stars.remove(&path);
        "お気に入りから解除"
    } else {
        state.desk.stars.insert(rel.to_owned());
        state.explorer.stars.insert(path);
        "お気に入りに追加"
    };
    persist(state);
    state.toasts.push(Toast::info(msg, Duration::from_secs(2)));
}
pub(super) fn commands<'a>() -> Vec<PickerItem<'a>> {
    use self::View::*;
    vec![
        ("最近開いたノート", "^R", Message::Desk(Recent)),
        ("お気に入り", "F2", Message::Desk(Stars)),
        ("お気に入りに追加・解除", "^G", Message::Star),
        ("Hermes 未読・更新", "^J", Message::Desk(Unread)),
        ("Hermes 新着一覧", "F4", Message::Desk(Inbox)),
        ("未読に戻す", "", Message::MarkUnread),
        ("プロジェクト別", "F3", Message::Desk(Projects)),
        ("開いているタブ", "^T", Message::Desk(Tabs)),
        ("集中表示・元に戻す", "F6", Message::Zen),
    ]
    .into_iter()
    .map(|(l, k, m)| PickerItem::new(l, m).key(k))
    .collect()
}
pub(super) fn show<'a>(state: &mut AppState<'a>, view: Option<View>) {
    if state.workspace == Workspace::File || state.splash_modal.visible {
        return;
    }
    let root = &state.vault.path;
    let d = &state.desk;
    let mut items = vec![];
    let title = match &view {
        None => "ノート検索  名前・本文",
        Some(View::Recent) => "最近開いたノート",
        Some(View::Stars) => "お気に入り",
        Some(View::Inbox) => "Hermes  新着順",
        Some(View::Unread) => "Hermes  未読・更新",
        Some(View::Projects) => "プロジェクト別",
        Some(View::Group(g)) => g.as_str(),
        Some(View::Tabs) => "タブ切替",
    };
    let mut counts = BTreeMap::new();
    let mut ranked = vec![];
    if view == Some(View::Tabs) {
        for (i, n) in state.tabs.notes().enumerate() {
            items.push(
                PickerItem::new(n.name(), Message::FocusTab(i))
                    .detail(relative_dir(root, n.path()))
                    .key(if i == state.tabs.active_index() {
                        "現在"
                    } else {
                        ""
                    }),
            );
        }
    } else {
        for n in state.explorer.notes() {
            let path = n.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let (feed, g) = group(rel);
            let star = d.stars.contains(rel);
            let recent = d.recent.iter().position(|p| p == rel);
            let mut key = "";
            let mut rank = (usize::from(!star), recent.unwrap_or(usize::MAX), 0);
            match &view {
                Some(View::Recent) => {
                    let Some(i) = recent else { continue };
                    rank = (0, i, 0)
                }
                Some(View::Stars) if !star => continue,
                Some(View::Projects) => {
                    *counts.entry(g).or_insert(0usize) += 1;
                    continue;
                }
                Some(View::Group(x)) if *x != g => continue,
                Some(View::Inbox | View::Unread) => {
                    if !feed {
                        continue;
                    }
                    let ts = stamp(path);
                    let unread = d.seen.get(rel).is_none_or(|seen| *seen < ts);
                    if !unread && view == Some(View::Unread) {
                        continue;
                    }
                    key = if unread { "未読" } else { "既読" };
                    rank = (0, 0, u64::MAX - ts);
                }
                _ => {}
            }
            let marker = if star {
                "★ "
            } else if state.tabs.notes().any(|o| o.path() == path) {
                "● "
            } else {
                ""
            };
            ranked.push((
                rank,
                PickerItem::new(
                    format!("{marker}{}", n.name()),
                    Message::OpenNote(path.to_owned()),
                )
                .detail(relative_dir(root, path))
                .key(key),
            ));
        }
        ranked.sort_by_key(|v| v.0);
        items.extend(ranked.into_iter().map(|v| v.1));
        items.extend(counts.into_iter().map(|(g, c)| {
            PickerItem::new(g.clone(), Message::Desk(View::Group(g))).key(format!("{c}件"))
        }));
    }
    state.picker.open(Spec {
        title: title.into(),
        items,
        filterable: true,
        placement: Placement::Center,
        empty_text: if view == Some(View::Unread) {
            "未読のノートはありません"
        } else {
            "該当するノートなし"
        }
        .into(),
    });
    state.worker = None;
    if !matches!(view, Some(View::Projects | View::Tabs)) {
        state.picker.preview = true;
        state.picker.busy = true;
        let paths: Vec<_> = state
            .picker
            .visible_items()
            .filter_map(|i| {
                if let Message::OpenNote(p) = &i.message {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect();
        let (tx, rx) = mpsc::channel();
        state.worker = Some(Arc::new(Mutex::new(rx)));
        let base = root.canonicalize().ok();
        thread::spawn(move || {
            let mut batch = vec![];
            let mut remaining = 64usize * 1024 * 1024;
            for (idx, p) in paths.into_iter().enumerate() {
                if remaining == 0 {
                    break;
                }
                let Ok(real) = p.canonicalize() else { continue };
                if !base.as_ref().is_some_and(|b| real.starts_with(b)) || !real.is_file() {
                    continue;
                }
                use std::io::Read;
                let mut raw = Vec::new();
                if let Ok(file) = fs::File::open(real) {
                    if file
                        .take(remaining.min(1024 * 1024) as u64)
                        .read_to_end(&mut raw)
                        .is_ok()
                    {
                        remaining -= raw.len();
                        let text = String::from_utf8_lossy(&raw)
                            .replace(|c: char| c.is_control() && c != '\n', " ");
                        batch.push((idx, text));
                    }
                }
                if batch.len() >= 64 && tx.send(std::mem::take(&mut batch)).is_err() {
                    return;
                }
            }
            let _ = tx.send(batch);
        });
    }
}
pub(super) type Worker = Arc<Mutex<Receiver<Vec<(usize, String)>>>>;
pub(super) fn poll(state: &mut AppState) {
    if !state.picker.preview {
        state.worker = None;
        return;
    }
    let Some(rx) = state.worker.clone() else {
        return;
    };
    let mut changed = false;
    if let Ok(lock) = rx.lock() {
        loop {
            match lock.try_recv() {
                Ok(batch) => {
                    for (i, text) in batch {
                        state.picker.body(i, text);
                        changed = true
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => {
                    state.worker = None;
                    break;
                }
            }
        }
    }
    state.picker.busy = state.worker.is_some();
    if changed {
        state.picker.refresh_body()
    }
}
pub(super) fn rename(state: &mut AppState, old: &Path, new: &Path) {
    let root = &state.vault.path;
    let (Ok(a), Ok(b)) = (old.strip_prefix(root), new.strip_prefix(root)) else {
        return;
    };
    let map = |p: PathBuf| match p.strip_prefix(a) {
        Ok(t) if t.as_os_str().is_empty() => b.to_owned(),
        Ok(t) => b.join(t),
        Err(_) => p,
    };
    let d = &mut state.desk;
    d.recent = std::mem::take(&mut d.recent).into_iter().map(map).collect();
    d.stars = std::mem::take(&mut d.stars).into_iter().map(map).collect();
    d.seen = std::mem::take(&mut d.seen)
        .into_iter()
        .map(|(p, t)| (map(p), t))
        .collect();
    state.explorer.stars = d.stars.iter().map(|p| root.join(p)).collect();
    persist(state);
}
