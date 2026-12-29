//! The part at the left side of the window which finds text in all files, like the one of code editors.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::text_selection::CCursorRange;
use eframe::egui::{self, Align, Align2, Color32, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::icons::{self, Symbol};
use crate::language::{Words, number};
use crate::search::{Found, Library, MAX_PLACES, Pattern, Place, Query, Search, Texts, file_name};
use crate::theme::Palette;

const ROW_HEIGHT: f32 = 22.0;
/// The search starts when nothing was typed for so many seconds.
const DELAY: f64 = 0.3;
const OPTION_SIZE: f32 = 20.0;

pub enum SearchAction {
    /// Shows a file, and a place in its content
    Open(usize, Option<Place>),
    /// Shows a file in the tree
    Reveal(usize),
}

/// A row of the results: a file, or a place in it
type Row = (usize, Option<usize>);

#[derive(Default)]
pub struct SearchPanel {
    query: Query,
    /// When the search starts after a change of the text
    starts_at: Option<f64>,
    error: Option<String>,
    search: Option<Search>,
    texts: Arc<Texts>,
    /// The position of each file when all are sorted by their paths
    ranks: Vec<usize>,
    /// The results by the positions of the files
    results: BTreeMap<usize, Found>,
    /// How many places there are in contents, and how many names have the text
    count: usize,
    /// Files whose places are hidden
    closed: HashSet<usize>,
    rows: Vec<Row>,
    selected: Option<Row>,
    wants_focus: bool,
    scroll_to_selected: bool,
    /// How far the results were scrolled in the last frame
    offset: f32,
}

impl SearchPanel {
    /// Lets the next typed letters replace the text.
    pub fn focus(&mut self) {
        self.wants_focus = true;
    }

    #[cfg(any(test, feature = "screenshots"))]
    pub fn is_running(&self) -> bool {
        self.starts_at.is_some() || self.search.as_ref().is_some_and(|search| search.is_running)
    }

    /// Starts a search without the field. The bits of `options` are those of the three buttons.
    #[cfg(feature = "screenshots")]
    pub fn look_for(&mut self, text: &str, options: usize) {
        let has = |bit| options & bit != 0;
        self.query = Query { text: text.to_owned(), is_case_sensitive: has(1), is_whole_word: has(2), is_regex: has(4) };
        self.starts_at = Some(0.0);
    }

    /// Opens a row of the results.
    #[cfg(feature = "screenshots")]
    pub fn choose(&mut self, row: usize) -> Option<SearchAction> {
        self.selected = Some(*self.rows.get(row)?);
        self.open_selected()
    }

    fn start<L: Library>(&mut self, ctx: &egui::Context, library: &Arc<L>, threads: usize) {
        self.clear_results();
        if self.query.text.is_empty() {
            return;
        }
        if self.ranks.is_empty() {
            let mut files: Vec<(String, usize)> = (0..library.count()).map(|file| (library.path(file).to_lowercase(), file)).collect();
            files.sort_unstable();
            self.ranks = vec![0; files.len()];
            files.iter().enumerate().for_each(|(rank, &(_, file))| self.ranks[file] = rank);
        }
        match Pattern::new(&self.query) {
            Ok(pattern) => {
                let ctx = ctx.clone();
                self.search = Some(Search::start(library, &self.texts, pattern, threads, move || ctx.request_repaint()));
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn clear_results(&mut self) {
        (self.starts_at, self.error, self.search, self.selected) = (None, None, None, None);
        self.results.clear();
        self.closed.clear();
        self.rows.clear();
        (self.count, self.offset) = (0, 0.0);
    }

    fn receive(&mut self) {
        let Some(search) = &mut self.search else { return };
        let mut is_changed = false;
        while let Some(mut found) = search.next() {
            is_changed = true;
            self.count += usize::from(!found.name.is_empty()) + found.places.len();
            let known = self.results.entry(self.ranks[found.file]).or_insert_with(|| Found { file: found.file, ..Default::default() });
            known.name.append(&mut found.name);
            known.places.append(&mut found.places);
        }
        if is_changed {
            self.update_rows();
        }
    }

    fn update_rows(&mut self) {
        self.rows.clear();
        for (&rank, found) in &self.results {
            self.rows.push((rank, None));
            if !self.closed.contains(&rank) {
                self.rows.extend((0..found.places.len()).map(|place| (rank, Some(place))));
            }
        }
    }

    fn toggle(&mut self, rank: usize) {
        if !self.closed.remove(&rank) {
            self.closed.insert(rank);
        }
        self.update_rows();
    }

    fn open_selected(&self) -> Option<SearchAction> {
        let (rank, place) = self.selected?;
        let found = self.results.get(&rank)?;
        Some(SearchAction::Open(found.file, place.and_then(|place| found.places.get(place)).cloned()))
    }

    pub fn show<L: Library>(
        &mut self,
        ui: &mut Ui,
        library: &Arc<L>,
        palette: &Palette,
        words: Words,
        threads: usize,
    ) -> Option<SearchAction> {
        self.show_title(ui, words);
        let old = self.query.clone();
        let is_confirmed = self.show_field(ui, palette, words);
        let now = ui.input(|i| i.time);
        if self.query.text != old.text {
            self.starts_at = Some(now + DELAY);
            ui.ctx().request_repaint_after_secs(DELAY as f32);
        }
        // Enter only starts the same search again if it did not find what was typed.
        let is_waiting = self.starts_at.is_some_and(|time| now >= time || is_confirmed);
        let has_new_options = Query { text: old.text.clone(), ..self.query.clone() } != old;
        if is_waiting || has_new_options {
            self.start(ui.ctx(), library, threads);
        } else if self.starts_at.is_some() {
            ui.ctx().request_repaint_after_secs(DELAY as f32 / 4.0);
        }
        self.receive();
        self.show_state(ui, palette, words);
        ui.add_space(4.0);
        self.show_results(ui, &**library, palette, words)
    }

    fn show_title(&mut self, ui: &mut Ui, words: Words) {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(RichText::new(words.pick("Search", "Tìm kiếm")).strong());
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(4.0);
                let has_results = !self.results.is_empty();
                let clear = words.pick("Clear the search", "Xóa tìm kiếm");
                if ui.add_enabled_ui(!self.query.text.is_empty(), |ui| icons::button(ui, Symbol::Close, clear)).inner.clicked() {
                    self.query.text.clear();
                    self.clear_results();
                    self.focus();
                }
                let close = words.pick("Close all files", "Thu gọn mọi file");
                if ui.add_enabled_ui(has_results, |ui| icons::button(ui, Symbol::CloseFolders, close)).inner.clicked() {
                    self.closed = self.results.keys().copied().collect();
                    self.update_rows();
                }
            });
        });
    }

    /// The field with the three buttons in it. Returns whether Enter was pressed.
    fn show_field(&mut self, ui: &mut Ui, palette: &Palette, words: Words) -> bool {
        // The letters must not arrive in the field too.
        let pressed = |ui: &Ui, key| {
            ui.input_mut(|i| {
                let is_pressed = i.consume_key(Modifiers::ALT, key);
                if is_pressed {
                    i.events.retain(|event| !matches!(event, egui::Event::Text(_)));
                }
                is_pressed
            })
        };
        let query = &mut self.query;
        for (key, option) in [(Key::C, &mut query.is_case_sensitive), (Key::W, &mut query.is_whole_word), (Key::R, &mut query.is_regex)] {
            *option ^= pressed(ui, key);
        }
        let mut is_confirmed = false;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let buttons = 3.0 * (OPTION_SIZE + 2.0);
            let margin = egui::Margin { left: 6, right: buttons as i8 + 4, top: 5, bottom: 5 };
            let field = egui::TextEdit::singleline(&mut query.text)
                .id_salt("search")
                .hint_text(words.pick("Text or file name", "Nội dung hoặc tên file"))
                .margin(margin)
                .desired_width(ui.available_width() - 8.0);
            let output = field.show(ui);
            let response = output.response.response;
            if std::mem::take(&mut self.wants_focus) {
                response.request_focus();
                let mut state = output.state;
                state.cursor.set_char_range(Some(CCursorRange::select_all_str(&query.text)));
                state.store(ui.ctx(), response.id);
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                is_confirmed = true;
                response.request_focus();
            }
            if self.error.is_some() {
                ui.painter().rect_stroke(response.rect, 4.0, Stroke::new(1.0, palette.error), StrokeKind::Inside);
            }
            let options = [
                ("Aa", words.pick("Match Case (Alt+C)", "Phân biệt chữ hoa, chữ thường (Alt+C)"), &mut query.is_case_sensitive),
                ("ab", words.pick("Match Whole Word (Alt+W)", "Khớp cả từ (Alt+W)"), &mut query.is_whole_word),
                (".*", words.pick("Use Regular Expression (Alt+R)", "Dùng biểu thức chính quy (Alt+R)"), &mut query.is_regex),
            ];
            let mut left = response.rect.right() - buttons - 1.0;
            for (text, hint, is_active) in options {
                let size = vec2(OPTION_SIZE, OPTION_SIZE);
                let rect = Rect::from_min_size(pos2(left, response.rect.center().y - OPTION_SIZE / 2.0), size);
                left += OPTION_SIZE + 2.0;
                show_option(ui, rect, text, hint, is_active, palette);
            }
        });
        is_confirmed
    }

    /// Tells what was found or what is wrong.
    fn show_state(&self, ui: &mut Ui, palette: &Palette, words: Words) {
        let (mut color, mut text) = (palette.muted, String::new());
        if let Some(error) = &self.error {
            (color, text) = (palette.error, format!("{}: {error}", words.pick("Invalid expression", "Biểu thức không hợp lệ")));
        } else if let Some(search) = &self.search {
            if self.count > 0 {
                let (results, files) = (number(self.count), number(self.results.len()));
                text = match words {
                    Words::English => format!("{results} results in {files} files"),
                    Words::Vietnamese => format!("{results} kết quả trong {files} file"),
                };
            } else if !search.is_running {
                text = words.pick("No results", "Không có kết quả").to_owned();
            }
            if search.is_running {
                let separator = if text.is_empty() { "" } else { " · " };
                let state = words.pick("searching", "đang tìm");
                text += &format!("{separator}{state} {} / {}", number(search.done()), number(search.total));
            }
        } else if self.query.text.is_empty() {
            text =
                words.pick("Finds text in the names and the content of all files.", "Tìm trong tên và nội dung của mọi file.").to_owned();
        }
        egui::Frame::NONE.inner_margin(egui::Margin { left: 8, right: 8, top: 0, bottom: 0 }).show(ui, |ui| {
            // An empty line keeps the results in their place.
            ui.label(RichText::new(if text.is_empty() { " " } else { &text }).color(color));
            if self.search.as_ref().is_some_and(Search::is_full) {
                let limit = number(MAX_PLACES);
                ui.colored_label(
                    palette.code.type_name,
                    match words {
                        Words::English => format!("Only {limit} places in files are shown."),
                        Words::Vietnamese => format!("Chỉ hiện {limit} chỗ trong nội dung file."),
                    },
                );
            }
        });
        if let Some(search) = self.search.as_ref().filter(|search| search.is_running) {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
            let part = search.done() as f32 / search.total.max(1) as f32;
            ui.painter().rect_filled(rect, 0.0, palette.border);
            ui.painter().rect_filled(rect.with_max_x(rect.left() + rect.width() * part), 0.0, palette.accent);
        }
    }

    fn show_results(&mut self, ui: &mut Ui, library: &impl Library, palette: &Palette, words: Words) -> Option<SearchAction> {
        // The keys belong to text fields while one is used.
        let mut action = if ui.ctx().text_edit_focused() { None } else { self.handle_keys(ui) };
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt("results");
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(row) = self.selected.and_then(|selected| self.rows.binary_search(&selected).ok())
        {
            let (top, height) = (row as f32 * ROW_HEIGHT, ui.available_height());
            if top < self.offset || top + ROW_HEIGHT > self.offset + height {
                area = area.vertical_scroll_offset((top - height / 2.0).max(0.0));
            }
        }
        let mut toggled = None;
        let mut selected = self.selected;
        let output = area.show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, range| {
            for &row in &self.rows[range] {
                let (rank, place) = row;
                let Some(found) = self.results.get(&rank) else { continue };
                let place = place.and_then(|place| found.places.get(place));
                let path = library.path(found.file);
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
                let painter = ui.painter_at(rect);
                if self.selected == Some(row) {
                    painter.rect_filled(rect.shrink2(vec2(4.0, 0.0)), 4.0, palette.selection);
                } else if response.hovered() {
                    painter.rect_filled(rect.shrink2(vec2(4.0, 0.0)), 4.0, palette.hover);
                }
                match place {
                    Some(place) => paint_place(ui, rect, place, palette),
                    None => paint_file(ui, rect, found, library, !self.closed.contains(&rank), palette),
                }
                let label = place.map_or(path, |place| &place.preview);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
                let response = if place.is_none() { response.on_hover_text(path) } else { response };
                if response.clicked() {
                    response.request_focus();
                    selected = Some(row);
                    let is_arrow = response.interact_pointer_pos().is_some_and(|p| p.x < rect.left() + 24.0);
                    if place.is_none() && is_arrow && !found.places.is_empty() {
                        toggled = Some(rank);
                    } else {
                        action = Some(SearchAction::Open(found.file, place.cloned()));
                    }
                }
                response.context_menu(|ui| {
                    if ui.button(words.pick("Show in the tree", "Hiện trong cây thư mục")).clicked() {
                        action = Some(SearchAction::Reveal(found.file));
                        ui.close();
                    }
                    if ui.button(words.pick("Copy path", "Chép đường dẫn")).clicked() {
                        ui.ctx().copy_text(path.to_owned());
                        ui.close();
                    }
                });
            }
        });
        self.offset = output.state.clamped_offset().y;
        self.selected = selected;
        if let Some(rank) = toggled {
            self.toggle(rank);
        }
        action
    }

    /// Moves through the results with the arrow keys.
    fn handle_keys(&mut self, ui: &Ui) -> Option<SearchAction> {
        let pressed = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        let last = self.rows.len().checked_sub(1)?;
        let current = self.selected.and_then(|selected| self.rows.binary_search(&selected).ok());
        let page = (ui.available_height() / ROW_HEIGHT) as usize;
        let target = if pressed(Key::ArrowDown) {
            current.map_or(0, |c| (c + 1).min(last))
        } else if pressed(Key::ArrowUp) {
            current?.saturating_sub(1)
        } else if pressed(Key::PageDown) {
            (current.unwrap_or(0) + page).min(last)
        } else if pressed(Key::PageUp) {
            current?.saturating_sub(page)
        } else {
            let (is_left, is_right) = (pressed(Key::ArrowLeft), pressed(Key::ArrowRight));
            let (rank, place) = self.rows[current?];
            if place.is_none() && (is_left || is_right) {
                if self.closed.contains(&rank) == is_right {
                    self.toggle(rank);
                }
                return None;
            }
            if !is_left {
                return None;
            }
            self.rows.binary_search(&(rank, None)).ok()?
        };
        self.selected = Some(self.rows[target]);
        self.scroll_to_selected = true;
        self.open_selected()
    }
}

/// A small button in the field
fn show_option(ui: &Ui, rect: Rect, text: &str, hint: &str, is_active: &mut bool, palette: &Palette) {
    let response = ui.interact(rect, ui.scope_id().with(("option", text)), Sense::click()).on_hover_cursor(egui::CursorIcon::Default);
    if response.clicked() {
        *is_active = !*is_active;
    }
    let is_on = *is_active;
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, is_on, hint));
    let painter = ui.painter();
    if is_on {
        painter.rect(rect, 3.0, palette.accent.gamma_multiply(0.3), Stroke::new(1.0, palette.accent), StrokeKind::Inside);
    } else if response.hovered() {
        painter.rect_filled(rect, 3.0, palette.hover);
    }
    let color = if is_on || response.hovered() { palette.strong } else { palette.muted };
    let center = rect.center();
    if text == "ab" {
        // The line below shows where the word ends.
        painter.text(center - vec2(0.0, 1.5), Align2::CENTER_CENTER, text, FontId::proportional(12.0), color);
        let (left, right, bottom) = (rect.left() + 3.5, rect.right() - 3.5, rect.bottom() - 3.5);
        let points = [pos2(left, bottom - 2.5), pos2(left, bottom), pos2(right, bottom), pos2(right, bottom - 2.5)];
        painter.add(egui::Shape::line(points.to_vec(), Stroke::new(1.0, color)));
    } else {
        painter.text(center, Align2::CENTER_CENTER, text, FontId::proportional(12.5), color);
    }
    response.on_hover_text(hint);
}

/// A text with marked parts on one line
fn marked_text(job: &mut LayoutJob, text: &str, marked: &[Range<usize>], size: f32, color: Color32, palette: &Palette) {
    let format = |color, background| TextFormat {
        font_id: FontId::proportional(size),
        color,
        background,
        valign: Align::Center,
        ..Default::default()
    };
    let mut position = 0;
    for range in marked {
        job.append(&text[position..range.start], 0.0, format(color, Color32::TRANSPARENT));
        job.append(&text[range.clone()], 0.0, format(palette.strong, palette.match_background));
        position = range.end;
    }
    job.append(&text[position..], 0.0, format(color, Color32::TRANSPARENT));
}

fn new_line() -> LayoutJob {
    let mut job = LayoutJob { break_on_newline: false, ..Default::default() };
    job.wrap.max_width = f32::INFINITY;
    job
}

fn paint_file(ui: &Ui, rect: Rect, found: &Found, library: &impl Library, is_open: bool, palette: &Palette) {
    let painter = ui.painter_at(rect);
    let path = library.path(found.file);
    let name = file_name(path);
    let mut right = rect.right() - 10.0;
    if !found.places.is_empty() {
        icons::chevron(&painter, rect.left_center() + vec2(15.0, 0.0), is_open, palette.muted);
        let count = painter.layout_no_wrap(number(found.places.len()), FontId::proportional(11.0), palette.text);
        let badge = Rect::from_min_max(pos2(right - count.size().x - 10.0, rect.center().y - 8.0), pos2(right, rect.center().y + 8.0));
        painter.rect_filled(badge, 8.0, palette.border);
        painter.galley(badge.center() - count.size() / 2.0, count, palette.text);
        right = badge.left() - 6.0;
    }
    let icon = Rect::from_center_size(rect.left_center() + vec2(32.0, 0.0), vec2(15.0, 15.0));
    icons::file(&painter, icon, library.kind(found.file), palette);
    let mut job = new_line();
    marked_text(&mut job, name, &found.name, 13.5, palette.text, palette);
    let folder = path[..path.len() - name.len()].trim_end_matches('/');
    marked_text(&mut job, &format!("  {folder}"), &[], 11.5, palette.muted, palette);
    let galley = painter.layout_job(job);
    let clipped = painter.with_clip_rect(rect.with_max_x(right).intersect(ui.clip_rect()));
    clipped.galley(pos2(rect.left() + 44.0, rect.center().y - galley.size().y / 2.0), galley, palette.text);
}

fn paint_place(ui: &Ui, rect: Rect, place: &Place, palette: &Palette) {
    let painter = ui.painter_at(rect);
    let mut job = new_line();
    marked_text(&mut job, &format!("{}   ", place.line + 1), &[], 11.0, palette.muted, palette);
    // Tabs would have another width than in the content.
    let preview = place.preview.replace('\t', " ");
    marked_text(&mut job, &preview, std::slice::from_ref(&place.marked), 12.5, palette.text, palette);
    let galley = painter.layout_job(job);
    painter.galley(pos2(rect.left() + 44.0, rect.center().y - galley.size().y / 2.0), galley, palette.text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::tests::Shelf;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use ripper_core::project::FileKind;

    #[derive(Default)]
    struct Shown {
        panel: SearchPanel,
        action: Option<SearchAction>,
    }

    fn open() -> Harness<'static, Shown> {
        let shelf = Arc::new(Shelf(vec![
            ("Assets/b/Enemy.cs", FileKind::Script, "class Enemy {}\n\tint enemyCount;"),
            ("Assets/a/enemy.png", FileKind::Texture, ""),
            ("Assets/a/Player.cs", FileKind::Script, "class Player {}"),
        ]));
        let show = move |ui: &mut Ui, state: &mut Shown| {
            if let Some(action) = state.panel.show(ui, &shelf, &crate::theme::DARK, Words::English, 2) {
                state.action = Some(action);
            }
        };
        let mut state = Shown::default();
        state.panel.focus();
        let mut harness = Harness::builder().with_size(vec2(400.0, 500.0)).allow_missing_glyphs().build_ui_state(show, state);
        harness.step();
        harness
    }

    fn wait(harness: &mut Harness<Shown>) {
        harness.step();
        for _ in 0..500 {
            if !harness.state().panel.is_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            harness.step();
        }
        assert!(!harness.state().panel.is_running());
        harness.step();
    }

    fn type_text(harness: &mut Harness<Shown>, text: &str) {
        harness.event(egui::Event::Text(text.to_owned()));
        wait(harness);
    }

    fn rows(harness: &Harness<Shown>) -> Vec<Row> {
        harness.state().panel.rows.clone()
    }

    #[test]
    fn typed_text_is_found_and_opened() {
        let mut harness = open();
        type_text(&mut harness, "enemy");
        // The picture is the first file, and the script comes after the one without the text.
        assert_eq!(rows(&harness), [(0, None), (2, None), (2, Some(0)), (2, Some(1))]);
        harness.get_by_label("4 results in 2 files");
        harness.get_by_role_and_label(Role::Button, "int enemyCount;").click();
        harness.step();
        harness.step();
        let Some(SearchAction::Open(0, Some(place))) = harness.state_mut().action.take() else { panic!("the place is not opened") };
        assert_eq!((place.line, place.range), (1, 5..10));
        // The row has the focus now, so the keys move the selection.
        harness.key_press(Key::ArrowUp);
        harness.step();
        assert_eq!(harness.state().panel.selected, Some((2, Some(0))));
        harness.key_press(Key::ArrowLeft);
        harness.step();
        harness.key_press(Key::ArrowLeft);
        harness.step();
        assert_eq!(rows(&harness), [(0, None), (2, None)]);
    }

    #[test]
    fn buttons_and_keys_change_the_search() {
        let mut harness = open();
        type_text(&mut harness, "enemy");
        harness.get_by_role_and_label(Role::CheckBox, "Match Case (Alt+C)").click();
        wait(&mut harness);
        assert_eq!(rows(&harness), [(0, None), (2, None), (2, Some(0))]);
        harness.key_press_modifiers(Modifiers::ALT, Key::W);
        // Windows also sends the letter.
        harness.event(egui::Event::Text("w".to_owned()));
        wait(&mut harness);
        assert_eq!(rows(&harness), [(0, None)]);
        assert_eq!(harness.state().panel.query.text, "enemy");
    }

    #[test]
    fn invalid_expressions_are_explained() {
        let mut harness = open();
        harness.state_mut().panel.query.is_regex = true;
        type_text(&mut harness, "(enemy");
        harness.get_by_label("Invalid expression: unclosed group");
        type_text(&mut harness, "|player)");
        assert_eq!(rows(&harness).len(), 6);
    }
}
