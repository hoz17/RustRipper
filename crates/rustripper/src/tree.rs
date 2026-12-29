//! The files of a project as a tree of folders, in the way in which websites for git show them.

use std::collections::{HashMap, HashSet};

use eframe::egui::{self, Align2, Color32, FontId, Key, Rect, Sense, Stroke, Ui, pos2, vec2};
use ripper_core::project::{FileKind, Project};

use crate::icons;
use crate::theme::Palette;

pub struct Node {
    pub name: String,
    /// The path from the root, which has an empty path.
    pub path: String,
    pub parent: usize,
    pub children: Vec<usize>,
    /// The number of the file, or nothing for folders.
    pub file: Option<usize>,
    kind: Option<FileKind>,
    /// The number of files in a folder and the folders in it, without those which are filtered out.
    pub count: usize,
}

/// A line of the tree which can be seen.
struct Row {
    node: usize,
    depth: usize,
    /// Folders which only contain one folder are on one line.
    label: String,
}

pub struct Tree {
    pub nodes: Vec<Node>,
    open: HashSet<usize>,
    rows: Vec<Row>,
    pub selected: usize,
    pub filter: String,
    /// The kinds of files which are shown. All of them are shown if it is empty.
    pub kinds: Vec<FileKind>,
    applied_filter: (String, Vec<FileKind>),
    /// Folders which were closed while there is a filter. All others are open then.
    closed: HashSet<usize>,
    scroll_to_selected: bool,
    /// How far the tree was scrolled in the last frame.
    offset: f32,
}

pub const ROOT: usize = 0;
const ROW_HEIGHT: f32 = 24.0;
const INDENT: f32 = 14.0;

pub enum TreeAction {
    Select(usize),
    Export(usize),
}

impl Tree {
    pub fn new(project: &Project) -> Self {
        Self::from_paths(project.files.iter().map(|f| (f.path.as_str(), f.kind)))
    }

    fn from_paths<'a>(paths: impl Iterator<Item = (&'a str, FileKind)>) -> Self {
        let node = |name: &str, path: &str, parent| Node {
            name: name.to_owned(),
            path: path.to_owned(),
            parent,
            children: Vec::new(),
            file: None,
            kind: None,
            count: 0,
        };
        let mut nodes = vec![node("", "", ROOT)];
        let mut folders: HashMap<String, usize> = HashMap::new();
        for (index, (path, kind)) in paths.enumerate() {
            let (mut parent, mut start) = (ROOT, 0);
            while let Some(length) = path[start..].find('/') {
                let folder = &path[..start + length];
                parent = match folders.get(folder) {
                    Some(&known) => known,
                    None => {
                        nodes.push(node(&path[start..start + length], folder, parent));
                        let new = nodes.len() - 1;
                        nodes[parent].children.push(new);
                        folders.insert(folder.to_owned(), new);
                        new
                    }
                };
                start += length + 1;
            }
            let mut file = node(&path[start..], path, parent);
            file.file = Some(index);
            file.kind = Some(kind);
            nodes.push(file);
            let new = nodes.len() - 1;
            nodes[parent].children.push(new);
        }
        let keys: Vec<(bool, String)> = nodes.iter().map(|n| (n.file.is_some(), n.name.to_lowercase())).collect();
        for node in &mut nodes {
            node.children.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
        }
        let mut result = Self {
            nodes,
            open: HashSet::new(),
            rows: Vec::new(),
            selected: ROOT,
            filter: String::new(),
            kinds: Vec::new(),
            applied_filter: Default::default(),
            closed: HashSet::new(),
            scroll_to_selected: false,
            offset: 0.0,
        };
        if let Some(&assets) = result.nodes[ROOT].children.iter().find(|&&c| result.nodes[c].name == "Assets") {
            result.open.insert(assets);
        }
        result.apply_filter();
        result
    }

    /// Whether only some of the files are shown
    pub fn is_filtered(&self) -> bool {
        !self.applied_filter.0.is_empty() || !self.applied_filter.1.is_empty()
    }

    /// What a folder contains, without the files which are filtered out
    pub fn shown_children(&self, node: usize) -> Vec<usize> {
        self.nodes[node].children.iter().copied().filter(|&child| self.nodes[child].count > 0).collect()
    }

    /// The kinds of all files with their numbers, whether they are shown or not
    pub fn kind_counts(&self) -> HashMap<FileKind, usize> {
        let mut result = HashMap::new();
        self.nodes.iter().filter_map(|n| n.kind).for_each(|kind| *result.entry(kind).or_default() += 1);
        result
    }

    /// All files in a folder and the folders in it.
    pub fn files_below(&self, node: usize) -> Vec<usize> {
        let mut result = Vec::new();
        let mut waiting = vec![node];
        while let Some(node) = waiting.pop() {
            result.extend(self.nodes[node].file);
            waiting.extend(&self.nodes[node].children);
        }
        result
    }

    /// Selects a node and opens the folders around it.
    pub fn reveal(&mut self, node: usize) {
        self.selected = node;
        let mut parent = self.nodes[node].parent;
        while parent != ROOT {
            self.open.insert(parent);
            self.closed.remove(&parent);
            parent = self.nodes[parent].parent;
        }
        if self.nodes[node].file.is_none() {
            self.open.insert(node);
            self.closed.remove(&node);
        }
        self.scroll_to_selected = true;
        self.update_rows();
    }

    pub fn node_with_file(&self, file: usize) -> Option<usize> {
        self.nodes.iter().position(|n| n.file == Some(file))
    }

    #[cfg(feature = "screenshots")]
    pub fn node_with_path(&self, path: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.path == path)
    }

    pub fn close_all(&mut self) {
        if self.is_filtered() {
            self.closed = (1..self.nodes.len()).filter(|&n| self.nodes[n].file.is_none()).collect();
        } else {
            self.open.clear();
        }
        self.update_rows();
    }

    /// Finds the files whose paths contain all words of the filter and which have one of the wanted kinds.
    fn apply_filter(&mut self) {
        self.applied_filter = (self.filter.trim().to_lowercase(), self.kinds.clone());
        self.closed.clear();
        let (text, kinds) = &self.applied_filter;
        let words: Vec<&str> = text.split_whitespace().collect();
        for node in &mut self.nodes {
            let is_wanted = node.kind.is_some_and(|kind| kinds.is_empty() || kinds.contains(&kind))
                && (words.is_empty() || {
                    let path = node.path.to_lowercase();
                    words.iter().all(|word| path.contains(word))
                });
            node.count = usize::from(is_wanted);
        }
        // Children always come after their parents.
        for index in (1..self.nodes.len()).rev() {
            let (count, parent) = (self.nodes[index].count, self.nodes[index].parent);
            self.nodes[parent].count += count;
        }
        self.scroll_to_selected = true;
        self.update_rows();
    }

    fn update_rows(&mut self) {
        let mut rows = Vec::new();
        self.add_rows(ROOT, 0, &mut rows);
        self.rows = rows;
    }

    fn add_rows(&self, node: usize, depth: usize, rows: &mut Vec<Row>) {
        for child in self.shown_children(node) {
            let mut last = child;
            let mut label = self.nodes[child].name.clone();
            while let [only] = self.shown_children(last)[..]
                && self.nodes[only].file.is_none()
            {
                last = only;
                label.push('/');
                label.push_str(&self.nodes[only].name);
            }
            rows.push(Row { node: last, depth, label });
            if self.nodes[last].file.is_none() && self.is_open(last) {
                self.add_rows(last, depth + 1, rows);
            }
        }
    }

    fn is_open(&self, node: usize) -> bool {
        if self.is_filtered() { !self.closed.contains(&node) } else { self.open.contains(&node) }
    }

    fn toggle(&mut self, node: usize) {
        let set = if self.is_filtered() { &mut self.closed } else { &mut self.open };
        if !set.remove(&node) {
            set.insert(node);
        }
        self.update_rows();
    }

    /// Moves the selection with the arrow keys.
    fn handle_keys(&mut self, ui: &Ui) -> Option<TreeAction> {
        let pressed = |key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let current = self.rows.iter().position(|r| r.node == self.selected);
        let last = self.rows.len().checked_sub(1)?;
        let page = (ui.clip_rect().height() / ROW_HEIGHT) as usize;
        let target = if pressed(Key::ArrowDown) {
            current.map_or(0, |c| (c + 1).min(last))
        } else if pressed(Key::ArrowUp) {
            current?.saturating_sub(1)
        } else if pressed(Key::PageDown) {
            (current.unwrap_or(0) + page).min(last)
        } else if pressed(Key::PageUp) {
            current?.saturating_sub(page)
        } else if pressed(Key::Home) {
            0
        } else if pressed(Key::End) {
            last
        } else if pressed(Key::ArrowRight) || pressed(Key::Enter) {
            let node = self.rows[current?].node;
            if self.nodes[node].file.is_none() && !self.is_open(node) {
                self.toggle(node);
            }
            return None;
        } else if pressed(Key::ArrowLeft) {
            let current = current?;
            let node = self.rows[current].node;
            if self.nodes[node].file.is_none() && self.is_open(node) {
                self.toggle(node);
                return None;
            }
            self.rows[..current].iter().rposition(|r| r.depth < self.rows[current].depth)?
        } else {
            return None;
        };
        self.scroll_to_selected = true;
        Some(TreeAction::Select(self.rows[target].node))
    }

    pub fn show(&mut self, ui: &mut Ui, project: &Project, palette: &Palette, texts: &TreeTexts) -> Option<TreeAction> {
        if self.filter.trim().to_lowercase() != self.applied_filter.0 || self.kinds != self.applied_filter.1 {
            self.apply_filter();
        }
        let mut action = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        let selected_row = self.rows.iter().position(|r| r.node == self.selected);
        let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt("files");
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(row) = selected_row
        {
            let (top, height) = (row as f32 * ROW_HEIGHT, ui.available_height());
            if top < self.offset || top + ROW_HEIGHT > self.offset + height {
                area = area.vertical_scroll_offset((top - height / 2.0).max(0.0));
            }
        }
        let mut toggled = None;
        let output = area.show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, range| {
            for index in range {
                let row = &self.rows[index];
                let node = &self.nodes[row.node];
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
                let is_selected = self.selected == row.node;
                self.paint_row(ui, rect, row, project, palette, is_selected, response.hovered());
                if response.clicked() {
                    response.request_focus();
                    if node.file.is_none() {
                        toggled = Some(row.node);
                    }
                    action = Some(TreeAction::Select(row.node));
                }
                response.context_menu(|ui| {
                    if ui.button(if node.file.is_some() { texts.export_file } else { texts.export_folder }).clicked() {
                        action = Some(TreeAction::Export(row.node));
                        ui.close();
                    }
                    if ui.button(texts.copy_path).clicked() {
                        ui.ctx().copy_text(node.path.clone());
                        ui.close();
                    }
                });
            }
        });
        self.offset = output.state.clamped_offset().y;
        if let Some(node) = toggled {
            self.toggle(node);
        }
        // The keys belong to text fields while one is used.
        if !ui.ctx().text_edit_focused() {
            action = action.or(self.handle_keys(ui));
        }
        action
    }

    #[expect(clippy::too_many_arguments)]
    fn paint_row(&self, ui: &Ui, rect: Rect, row: &Row, project: &Project, palette: &Palette, is_selected: bool, is_hovered: bool) {
        let painter = ui.painter_at(rect);
        let inner = rect.shrink2(vec2(6.0, 1.0));
        if is_selected {
            painter.rect_filled(inner, 6.0, palette.selection);
            painter.rect_filled(Rect::from_min_size(rect.min + vec2(1.0, 4.0), vec2(3.0, rect.height() - 8.0)), 1.5, palette.accent);
        } else if is_hovered {
            painter.rect_filled(inner, 6.0, palette.hover);
        }
        let left = rect.left() + 12.0;
        for level in 0..row.depth {
            let x = (left + level as f32 * INDENT + 6.0).round() + 0.5;
            painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, palette.border));
        }
        let x = left + row.depth as f32 * INDENT;
        let node = &self.nodes[row.node];
        let center = rect.center().y;
        let icon = Rect::from_center_size(pos2(x + 23.0, center), vec2(16.0, 16.0));
        match node.file {
            Some(file) => icons::file(&painter, icon, project.files[file].kind, palette),
            None => {
                let is_open = self.is_open(row.node);
                icons::chevron(&painter, pos2(x + 6.0, center), is_open, palette.muted);
                icons::folder(&painter, icon, is_open, palette);
            }
        }
        let color = if is_selected { palette.strong } else { palette.text };
        let font = FontId::proportional(13.5);
        let galley = painter.layout_no_wrap(row.label.clone(), font, color);
        painter.galley(pos2(x + 36.0, center - galley.size().y / 2.0), galley, Color32::PLACEHOLDER);
        if node.file.is_none() && is_hovered {
            let text = node.count.to_string();
            let position = pos2(rect.right() - 14.0, center);
            painter.rect_filled(
                Rect::from_min_max(pos2(position.x - 9.0 * text.len() as f32, rect.top() + 2.0), rect.max - vec2(8.0, 2.0)),
                4.0,
                palette.panel,
            );
            painter.text(position, Align2::RIGHT_CENTER, text, FontId::proportional(11.5), palette.muted);
        }
    }
}

pub struct TreeTexts {
    pub export_file: &'static str,
    pub export_folder: &'static str,
    pub copy_path: &'static str,
}

/// The order of the kinds in statistics.
pub fn kind_counts(project: &Project, files: &[usize]) -> Vec<(FileKind, usize)> {
    let mut counts: HashMap<FileKind, usize> = HashMap::new();
    for &file in files {
        *counts.entry(project.files[file].kind).or_default() += 1;
    }
    let mut result: Vec<_> = counts.into_iter().collect();
    result.sort_by_key(|&(kind, count)| (std::cmp::Reverse(count), format!("{kind:?}")));
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(tree: &Tree) -> Vec<String> {
        tree.rows.iter().map(|r| format!("{}{}", " ".repeat(r.depth), r.label)).collect()
    }

    fn tree(paths: &[&str]) -> Tree {
        let kind = |path: &str| if path.ends_with(".png") { FileKind::Texture } else { FileKind::Text };
        Tree::from_paths(paths.iter().map(|path| (*path, kind(path))))
    }

    #[test]
    fn folders_come_first_and_single_ones_are_joined() {
        let mut tree = tree(&["Assets/b.txt", "Assets/A/B/c.txt", "Assets/A/B/a.txt", "x.txt"]);
        assert_eq!(labels(&tree), ["Assets", " A/B", " b.txt", "x.txt"]);
        let folder = tree.nodes.iter().position(|n| n.path == "Assets/A/B").unwrap();
        tree.reveal(folder);
        assert_eq!(labels(&tree), ["Assets", " A/B", "  a.txt", "  c.txt", " b.txt", "x.txt"]);
        assert_eq!(tree.nodes[ROOT].count, 4);
        assert_eq!(tree.files_below(folder).len(), 2);
    }

    #[test]
    fn filters_show_matching_files_in_open_folders() {
        let mut tree = tree(&["Assets/A/red car.png", "Assets/B/blue car.png", "Packages/m.json"]);
        tree.filter = "CAR red".to_owned();
        tree.apply_filter();
        assert_eq!(labels(&tree), ["Assets/A", " red car.png"]);
        assert_eq!(tree.nodes[ROOT].count, 1);
    }

    #[test]
    fn kinds_can_be_filtered_and_folders_closed() {
        let mut tree = tree(&["Assets/A/a.png", "Assets/A/a.txt", "Assets/B/b.txt", "Assets/c.png"]);
        tree.kinds = vec![FileKind::Texture];
        tree.apply_filter();
        assert_eq!(labels(&tree), ["Assets", " A", "  a.png", " c.png"]);
        let folder = tree.rows[1].node;
        assert_eq!((tree.nodes[folder].count, tree.files_below(folder).len()), (1, 2));
        tree.toggle(folder);
        assert_eq!(labels(&tree), ["Assets", " A", " c.png"]);
        tree.filter = "c".to_owned();
        tree.apply_filter();
        assert_eq!(labels(&tree), ["Assets", " c.png"]);
        // The folders are as before without a filter.
        (tree.filter, tree.kinds) = (String::new(), Vec::new());
        tree.apply_filter();
        assert_eq!(labels(&tree), ["Assets", " A", " B", " c.png"]);
        assert_eq!(tree.kind_counts()[&FileKind::Text], 2);
    }
}
