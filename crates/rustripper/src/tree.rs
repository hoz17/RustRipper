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
    /// The number of files in a folder and the folders in it.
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
    applied_filter: String,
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
        Self::from_paths(project.files.iter().map(|f| f.path.as_str()))
    }

    fn from_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let node = |name: &str, path: &str, parent| Node {
            name: name.to_owned(),
            path: path.to_owned(),
            parent,
            children: Vec::new(),
            file: None,
            count: 0,
        };
        let mut nodes = vec![node("", "", ROOT)];
        let mut folders: HashMap<String, usize> = HashMap::new();
        for (index, path) in paths.enumerate() {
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
            file.count = 1;
            nodes.push(file);
            let new = nodes.len() - 1;
            nodes[parent].children.push(new);
        }
        // Children always come after their parents.
        for index in (1..nodes.len()).rev() {
            let (count, parent) = (nodes[index].count, nodes[index].parent);
            nodes[parent].count += count;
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
            applied_filter: String::new(),
            scroll_to_selected: false,
            offset: 0.0,
        };
        if let Some(&assets) = result.nodes[ROOT].children.iter().find(|&&c| result.nodes[c].name == "Assets") {
            result.open.insert(assets);
        }
        result.update_rows();
        result
    }

    /// The number of files which have the name which is searched.
    pub fn shown_files(&self) -> usize {
        self.rows.iter().filter(|r| self.nodes[r.node].file.is_some()).count()
    }

    /// All files in a folder and the folders in it.
    pub fn files_below(&self, node: usize) -> Vec<usize> {
        let mut result = Vec::with_capacity(self.nodes[node].count);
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
            parent = self.nodes[parent].parent;
        }
        if self.nodes[node].file.is_none() {
            self.open.insert(node);
        }
        self.scroll_to_selected = true;
        self.update_rows();
    }

    #[cfg(feature = "screenshots")]
    pub fn node_with_path(&self, path: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.path == path)
    }

    pub fn close_all(&mut self) {
        self.open.clear();
        self.update_rows();
    }

    fn update_rows(&mut self) {
        self.applied_filter = self.filter.trim().to_lowercase();
        let words: Vec<&str> = self.applied_filter.split_whitespace().collect();
        let mut rows = Vec::new();
        if words.is_empty() {
            self.add_rows(ROOT, 0, None, &mut rows);
        } else {
            // Shows the files whose paths contain all words, and the folders around them.
            let mut wanted = vec![false; self.nodes.len()];
            for index in (1..self.nodes.len()).rev() {
                let node = &self.nodes[index];
                if !wanted[index] && node.file.is_some() {
                    let path = node.path.to_lowercase();
                    wanted[index] = words.iter().all(|word| path.contains(word));
                }
                if wanted[index] {
                    wanted[node.parent] = true;
                }
            }
            self.add_rows(ROOT, 0, Some(&wanted), &mut rows);
        }
        self.rows = rows;
    }

    fn add_rows(&self, node: usize, depth: usize, wanted: Option<&[bool]>, rows: &mut Vec<Row>) {
        for &child in &self.nodes[node].children {
            if wanted.is_some_and(|w| !w[child]) {
                continue;
            }
            let mut last = child;
            let mut label = self.nodes[child].name.clone();
            while let [only] = self.nodes[last].children[..]
                && self.nodes[only].file.is_none()
            {
                last = only;
                label.push('/');
                label.push_str(&self.nodes[only].name);
            }
            rows.push(Row { node: last, depth, label });
            if self.nodes[last].file.is_none() && (wanted.is_some() || self.open.contains(&last)) {
                self.add_rows(last, depth + 1, wanted, rows);
            }
        }
    }

    fn toggle(&mut self, node: usize) {
        if !self.open.remove(&node) {
            self.open.insert(node);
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
            if self.nodes[node].file.is_none() && !self.open.contains(&node) {
                self.toggle(node);
            }
            return None;
        } else if pressed(Key::ArrowLeft) {
            let current = current?;
            let node = self.rows[current].node;
            if self.open.contains(&node) {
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
        if self.filter.trim().to_lowercase() != self.applied_filter {
            self.update_rows();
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
                let is_open = !self.applied_filter.is_empty() || self.open.contains(&row.node);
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

    #[test]
    fn folders_come_first_and_single_ones_are_joined() {
        let mut tree = Tree::from_paths(["Assets/b.txt", "Assets/A/B/c.txt", "Assets/A/B/a.txt", "x.txt"].into_iter());
        assert_eq!(labels(&tree), ["Assets", " A/B", " b.txt", "x.txt"]);
        let folder = tree.nodes.iter().position(|n| n.path == "Assets/A/B").unwrap();
        tree.reveal(folder);
        assert_eq!(labels(&tree), ["Assets", " A/B", "  a.txt", "  c.txt", " b.txt", "x.txt"]);
        assert_eq!(tree.nodes[ROOT].count, 4);
        assert_eq!(tree.files_below(folder).len(), 2);
    }

    #[test]
    fn filters_show_matching_files_in_open_folders() {
        let mut tree = Tree::from_paths(["Assets/A/red car.png", "Assets/B/blue car.png", "Packages/m.json"].into_iter());
        tree.filter = "CAR red".to_owned();
        tree.update_rows();
        assert_eq!(labels(&tree), ["Assets", " A", "  red car.png"]);
        assert_eq!(tree.shown_files(), 1);
    }
}
