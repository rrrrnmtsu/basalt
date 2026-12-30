use std::{
    cmp::Ordering,
    collections::HashSet,
    path::{Path, PathBuf},
};

use basalt_core::obsidian::{Note, VaultEntry};
use ratatui::widgets::ListState;

use crate::config::{Symbols, Theme};

use super::Item;

#[derive(Debug, Default, Copy, Clone, PartialEq)]
pub enum Sort {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Default, Copy, Clone, PartialEq)]
pub enum Visibility {
    Hidden,
    #[default]
    Visible,
    FullWidth,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ExplorerState {
    pub(crate) stars: HashSet<PathBuf>,
    pub(crate) browsing: bool,
    pub(crate) title: String,
    pub(crate) selected_note: Option<Note>,
    pub(crate) selected_item_index: Option<usize>,
    pub(crate) selected_item_path: Option<PathBuf>,
    pub(crate) items: Vec<Item>,
    pub(crate) flat_items: Vec<(Item, usize)>,
    pub(crate) visibility: Visibility,
    pub(crate) active: bool,
    pub(crate) sort: Sort,
    pub(crate) list_state: ListState,

    pub(crate) symbols: Symbols,
    pub(crate) theme: Theme,

    pub(crate) editing: bool,

    /// Where the list rows were last drawn, for mapping mouse clicks to rows.
    pub(crate) list_area: ratatui::layout::Rect,
}

impl ExplorerState {
    pub fn set_theme(&mut self, theme: &Theme) {
        self.theme = *theme;
    }
}

pub fn flatten(sort: Sort, depth: usize) -> impl Fn(&Item) -> Vec<(Item, usize)> {
    move |item| match item {
        Item::File { .. } => vec![(item.clone(), depth)],
        Item::Directory {
            expanded: true,
            items,
            ..
        } => [(item.clone(), depth)]
            .into_iter()
            .chain({
                let mut items = items.clone();
                items.sort_by(sort_items_by(sort));
                items
                    .iter()
                    .flat_map(flatten(sort, depth + 1))
                    .collect::<Vec<_>>()
            })
            .collect(),
        Item::Directory {
            expanded: false, ..
        } => [(item.clone(), depth)].to_vec(),
    }
}

fn sort_items_by(sort: Sort) -> impl Fn(&Item, &Item) -> Ordering {
    move |a, b| match (a.is_dir(), b.is_dir()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (true, true) => natord::compare(a.name(), b.name()),
        _ => {
            let a = a.name().to_lowercase();
            let b = b.name().to_lowercase();
            match sort {
                Sort::Asc => natord::compare(&a, &b),
                Sort::Desc => natord::compare(&b, &a),
            }
        }
    }
}

impl ExplorerState {
    pub fn new(title: &str, items: Vec<VaultEntry>, symbols: &Symbols) -> Self {
        let items: Vec<Item> = items.into_iter().map(|entry| entry.into()).collect();
        let sort = Sort::default();

        let mut state = ExplorerState {
            title: title.to_string(),
            sort,
            active: true,
            visibility: Visibility::Visible,
            selected_item_index: None,
            selected_item_path: None,
            selected_note: None,
            symbols: symbols.clone(),
            list_state: ListState::default().with_selected(Some(0)),
            ..Default::default()
        };

        state.flatten_with_items(&items);
        state
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    fn map_to_item(expanded_dirs: &HashSet<PathBuf>, depth: usize, entry: VaultEntry) -> Item {
        match entry {
            VaultEntry::Directory {
                name,
                path,
                entries,
            } => Item::Directory {
                name,
                expanded: expanded_dirs.contains(&path),
                path,
                depth,
                items: entries
                    .into_iter()
                    .map(|entry| Self::map_to_item(expanded_dirs, depth + 1, entry))
                    .collect(),
            },
            VaultEntry::File(note) => Item::File { note, depth },
        }
    }

    pub fn with_entries(&mut self, entries: Vec<VaultEntry>, select: Option<PathBuf>) {
        self.rebuild(entries);

        if let Some(index) = select.as_deref().and_then(|path| self.index_of(path)) {
            self.list_state.select(Some(index));
            self.selected_item_index = Some(index);
            self.selected_item_path = select;
        }
    }

    /// Rebuilds the tree from a background rescan, preserving the cursor and the
    /// picked note independently so an async vault change snaps neither one.
    pub fn refresh_entries(&mut self, entries: Vec<VaultEntry>) {
        let cursor = self.current_item().map(|item| item.path().to_path_buf());
        let picked = self.selected_item_path.clone();

        self.rebuild(entries);

        if let Some(index) = cursor.as_deref().and_then(|path| self.index_of(path)) {
            self.list_state.select(Some(index));
        }
        self.selected_item_index = picked.as_deref().and_then(|path| self.index_of(path));
        self.selected_item_path = picked;
    }

    pub(crate) fn restore_dirs(&mut self, dirs: &HashSet<PathBuf>) {
        fn visit(items: &mut [Item], dirs: &HashSet<PathBuf>) {
            for item in items {
                if let Item::Directory {
                    path,
                    expanded,
                    items,
                    ..
                } = item
                {
                    *expanded = dirs.contains(path);
                    visit(items, dirs)
                }
            }
        }
        visit(&mut self.items, dirs);
        self.flatten_with_sort(self.sort);
    }
    fn rebuild(&mut self, entries: Vec<VaultEntry>) {
        let expanded_dirs: HashSet<PathBuf> = self
            .flat_items
            .iter()
            .filter_map(|(item, _)| match item {
                Item::Directory {
                    path,
                    expanded: true,
                    ..
                } => Some(path.clone()),
                _ => None,
            })
            .collect();
        let items: Vec<Item> = entries
            .into_iter()
            .map(|entry| Self::map_to_item(&expanded_dirs, 0, entry))
            .collect();
        self.flatten_with_items(&items);
    }

    fn index_of(&self, path: &Path) -> Option<usize> {
        self.flat_items
            .iter()
            .position(|(item, _)| item.path() == path)
    }

    /// Resolves a wiki link target against the already loaded tree, with the same
    /// matching rules as [`basalt_core::obsidian::Vault::find_note`], so following a
    /// link does not walk the vault on disk.
    pub fn find_note(&self, name: &str) -> Option<&Note> {
        fn find<'a>(items: &'a [Item], name: &str) -> Option<&'a Note> {
            items.iter().find_map(|item| match item {
                Item::File { note, .. } if note.name().to_lowercase() == name => Some(note),
                Item::File { .. } => None,
                Item::Directory { items, .. } => find(items, name),
            })
        }

        let name = name.rsplit('/').next().unwrap_or(name).to_lowercase();
        find(&self.items, &name)
    }

    pub fn notes(&self) -> Vec<Note> {
        fn collect(items: &[Item], notes: &mut Vec<Note>) {
            for item in items {
                match item {
                    Item::File { note, .. } if is_markdown(note.path()) => notes.push(note.clone()),
                    Item::File { .. } => {}
                    Item::Directory { items, .. } => collect(items, notes),
                }
            }
        }

        fn is_markdown(path: &Path) -> bool {
            path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
            })
        }

        let mut notes = Vec::new();
        collect(&self.items, &mut notes);
        notes
    }

    pub fn reveal_path(&mut self, path: &Path) {
        self.browsing = false;
        if self.select_path(path) {
            return;
        }

        let items: Vec<Item> = path
            .ancestors()
            .skip(1)
            .fold(self.items.clone(), |items, dir| {
                items
                    .iter()
                    .map(|item| Self::toggle_item_in_tree(item, dir, true))
                    .collect()
            });

        self.flatten_with_items(&items);
        self.select_path(path);
    }

    fn select_path(&mut self, path: &Path) -> bool {
        if let Some(index) = self
            .flat_items
            .iter()
            .position(|(item, _)| item.path() == path)
        {
            self.list_state.select(Some(index));
            self.selected_item_index.replace(index);
            self.selected_item_path.replace(path.to_path_buf());
            true
        } else {
            false
        }
    }

    pub fn hide_pane(&mut self) {
        match self.visibility {
            Visibility::FullWidth => self.visibility = Visibility::Visible,
            Visibility::Visible => self.visibility = Visibility::Hidden,
            _ => {}
        }
    }

    pub fn expand_pane(&mut self) {
        match self.visibility {
            Visibility::Hidden => self.visibility = Visibility::Visible,
            Visibility::Visible => self.visibility = Visibility::FullWidth,
            _ => {}
        }
    }

    pub fn toggle(&mut self) {
        if self.is_open() {
            self.visibility = Visibility::Hidden;
        } else {
            self.visibility = Visibility::Visible;
        }
    }

    pub fn flatten_with_sort(&mut self, sort: Sort) {
        let mut items = self.items.clone();
        items.sort_by(sort_items_by(sort));

        self.flat_items = items.iter().flat_map(flatten(sort, 0)).collect();
        self.items = items;
        self.sort = sort;
    }

    pub fn flatten_with_items(&mut self, items: &[Item]) {
        let mut items = items.to_vec();
        items.sort_by(sort_items_by(self.sort));

        self.flat_items = items.iter().flat_map(flatten(self.sort, 0)).collect();
        self.items = items.to_vec();
    }

    pub fn sort(&mut self) {
        let sort = match self.sort {
            Sort::Asc => Sort::Desc,
            Sort::Desc => Sort::Asc,
        };

        self.flatten_with_sort(sort)
    }

    pub fn update_offset_mut(&mut self, window_height: usize) -> &Self {
        let height = window_height.max(1);
        let limit = self.flat_items.len().saturating_sub(height);
        let mut start = self.list_state.offset().min(limit);
        if !self.browsing {
            if let Some(row) = self.list_state.selected() {
                start = start
                    .clamp((row + 1).saturating_sub(height), row)
                    .min(limit);
            }
        }
        *self.list_state.offset_mut() = start;
        self
    }
    pub(crate) fn scroll_view(&mut self, delta: i32) {
        let max = self
            .flat_items
            .len()
            .saturating_sub(self.list_area.height as usize);
        let next = self
            .list_state
            .offset()
            .saturating_add_signed(delta as isize)
            .min(max);
        *self.list_state.offset_mut() = next;
        self.browsing = true;
    }
    fn toggle_item_in_tree(item: &Item, identifier: &Path, always_open: bool) -> Item {
        let item = item.clone();

        match item {
            Item::Directory {
                expanded,
                path,
                name,
                items,
                depth,
            } => {
                let expanded = if path == identifier {
                    if always_open {
                        true
                    } else {
                        !expanded
                    }
                } else {
                    expanded
                };

                Item::Directory {
                    name,
                    path,
                    expanded,
                    depth,
                    items: items
                        .iter()
                        .map(|child| Self::toggle_item_in_tree(child, identifier, always_open))
                        .collect(),
                }
            }
            _ => item,
        }
    }

    /// Opens the current item. Returns `Some(true)` when a note was selected, and `Some(false)`
    /// when a directory was toggled.
    pub fn open(&mut self) -> Option<bool> {
        let selected_item_index = self.list_state.selected()?;
        let current_item = self.flat_items.get(selected_item_index)?;

        match current_item {
            (Item::Directory { path, .. }, _) => {
                let items: Vec<Item> = self
                    .items
                    .iter()
                    .map(|item| Self::toggle_item_in_tree(item, path, true))
                    .collect();

                self.flatten_with_items(&items);
                Some(false)
            }
            (Item::File { note, .. }, _) => {
                self.selected_note = Some(note.clone());
                self.selected_item_index = Some(selected_item_index);
                self.selected_item_path = Some(note.path().to_path_buf());
                Some(true)
            }
        }
    }

    /// Selects the current item. Returns `true` when a note was selected,
    /// `false` when a directory was toggled or there is no current item.
    pub fn select(&mut self) -> bool {
        let Some(selected_item_index) = self.list_state.selected() else {
            return false;
        };

        let Some(current_item) = self.flat_items.get(selected_item_index) else {
            return false;
        };

        match current_item {
            (Item::Directory { path, .. }, _) => {
                let items: Vec<Item> = self
                    .items
                    .clone()
                    .iter()
                    .map(|item| Self::toggle_item_in_tree(item, path, false))
                    .collect();

                self.flatten_with_items(&items);
                false
            }
            (Item::File { note, .. }, _) => {
                self.selected_note = Some(note.clone());
                self.selected_item_index = Some(selected_item_index);
                self.selected_item_path = Some(note.path().to_path_buf());
                true
            }
        }
    }

    /// Collapses the selected folder, or when it is already collapsed (or a
    /// note), moves the selection to the folder that contains it.
    pub fn collapse_or_parent(&mut self) {
        let Some(index) = self.list_state.selected() else {
            return;
        };
        if let Some((
            Item::Directory {
                expanded: true,
                path,
                ..
            },
            _,
        )) = self.flat_items.get(index)
        {
            let path = path.clone();
            let items: Vec<Item> = self
                .items
                .iter()
                .map(|item| Self::toggle_item_in_tree(item, &path, false))
                .collect();
            self.flatten_with_items(&items);
            return;
        }
        let depth = self
            .flat_items
            .get(index)
            .map(|(_, depth)| *depth)
            .unwrap_or(0);
        if depth == 0 {
            return;
        }
        let parent = self.flat_items[..index]
            .iter()
            .rposition(|(item, item_depth)| {
                *item_depth + 1 == depth && matches!(item, Item::Directory { .. })
            });
        if let Some(parent) = parent {
            self.list_state.select(Some(parent));
        }
    }

    /// Expands the selected folder without collapsing an already open one.
    /// Returns `true` when the selection is a note instead.
    pub fn expand_or_is_note(&mut self) -> bool {
        match self.current_item() {
            Some(Item::Directory {
                expanded: false, ..
            }) => {
                self.open();
                false
            }
            Some(Item::Directory { .. }) => false,
            Some(Item::File { .. }) => true,
            None => false,
        }
    }

    /// Selects the row drawn at `row` (0 = first visible row).
    pub fn select_visible_row(&mut self, row: u16) -> bool {
        self.browsing = false;
        let index = self.list_state.offset() + usize::from(row);
        if index < self.flat_items.len() {
            self.list_state.select(Some(index));
            true
        } else {
            false
        }
    }

    /// The folder new notes go to: the selected folder, the selected note's
    /// folder, or `root`.
    pub fn target_dir(&self, root: &Path) -> PathBuf {
        match self.current_item() {
            Some(Item::Directory { path, .. }) => path.clone(),
            Some(Item::File { note, .. }) => note.path().parent().unwrap_or(root).to_path_buf(),
            None => root.to_path_buf(),
        }
    }

    pub fn directories(&self) -> Vec<PathBuf> {
        fn walk(items: &[Item], out: &mut Vec<PathBuf>) {
            for item in items {
                if let Item::Directory { path, items, .. } = item {
                    out.push(path.clone());
                    walk(items, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.items, &mut out);
        out
    }

    pub fn current_item(&self) -> Option<&Item> {
        let selected_item_index = self.list_state.selected()?;
        self.flat_items
            .get(selected_item_index)
            .map(|(item, _)| item)
    }

    pub fn selected_path(&self) -> Option<PathBuf> {
        self.selected_item_path.clone()
    }

    pub fn is_open(&self) -> bool {
        matches!(self.visibility, Visibility::Visible | Visibility::FullWidth)
    }

    pub fn next(&mut self, amount: usize) {
        let index = self.list_state.selected().map(|i| {
            i.saturating_add(amount)
                .min(self.flat_items.len().saturating_sub(1))
        });

        self.list_state.select(index);
    }

    pub fn previous(&mut self, amount: usize) {
        let index = self.list_state.selected().map(|i| i.saturating_sub(amount));

        self.list_state.select(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_entries_preserves_nested_file_depth() {
        let mut state = ExplorerState::default();

        let entries = vec![VaultEntry::Directory {
            name: "dir".into(),
            path: PathBuf::from("dir"),
            entries: vec![VaultEntry::File(Note::new_unchecked(
                "nested",
                &PathBuf::from("dir/nested"),
            ))],
        }];

        state.with_entries(entries, None);

        let Item::Directory { items, depth, .. } = &state.items[0] else {
            panic!("expected directory");
        };
        assert_eq!(*depth, 0);
        assert_eq!(items[0].depth(), 1, "nested file should keep its depth");
    }

    #[test]
    fn find_note_matches_name_in_collapsed_folder() {
        let mut state = ExplorerState::default();
        let entries = vec![VaultEntry::Directory {
            name: "dir".into(),
            path: PathBuf::from("dir"),
            entries: vec![VaultEntry::File(Note::new_unchecked(
                "Meeting Notes",
                &PathBuf::from("dir/Meeting Notes.md"),
            ))],
        }];
        state.with_entries(entries, None);

        let path = Some(Path::new("dir/Meeting Notes.md"));
        assert_eq!(state.find_note("Meeting Notes").map(Note::path), path);
        assert_eq!(state.find_note("meeting notes").map(Note::path), path);
        assert_eq!(state.find_note("other/Meeting Notes").map(Note::path), path);
        assert_eq!(state.find_note("Missing"), None);
    }

    #[test]
    fn reveal_path_moves_selection_to_matching_note() {
        let mut state = ExplorerState::default();
        let entries = vec![
            VaultEntry::File(Note::new_unchecked("first", &PathBuf::from("first.md"))),
            VaultEntry::File(Note::new_unchecked("second", &PathBuf::from("second.md"))),
        ];
        state.with_entries(entries, None);

        state.reveal_path(Path::new("second.md"));
        assert_eq!(state.list_state.selected(), Some(1));
        assert_eq!(
            state.selected_path().as_deref(),
            Some(Path::new("second.md"))
        );

        // An unknown path leaves the selection where it was.
        state.reveal_path(Path::new("missing.md"));
        assert_eq!(state.list_state.selected(), Some(1));
    }

    #[test]
    fn reveal_path_expands_collapsed_ancestor_folder() {
        let mut state = ExplorerState::default();
        let entries = vec![VaultEntry::Directory {
            name: "dir".into(),
            path: PathBuf::from("dir"),
            entries: vec![VaultEntry::File(Note::new_unchecked(
                "nested",
                &PathBuf::from("dir/nested.md"),
            ))],
        }];
        state.with_entries(entries, None);

        // The folder starts collapsed, so the note is not in the flattened view.
        assert!(!state
            .flat_items
            .iter()
            .any(|(item, _)| item.path() == Path::new("dir/nested.md")));

        // Revealing expands the folder and selects the note.
        state.reveal_path(Path::new("dir/nested.md"));
        assert_eq!(
            state.selected_path().as_deref(),
            Some(Path::new("dir/nested.md"))
        );
        assert!(state
            .flat_items
            .iter()
            .any(|(item, _)| item.path() == Path::new("dir/nested.md")));
    }
}
