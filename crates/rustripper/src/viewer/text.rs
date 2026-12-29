//! Shows text and source code. Only the visible lines are laid out, so files can be large.

use std::ops::Range;

use eframe::egui::{
    self, Align, Color32, FontId, Key, Rect, Sense, Ui, Vec2, pos2, text::CCursor, text::LayoutJob, text::TextFormat, vec2,
};

use crate::highlight::{Language, LineState, Token, highlight};
use crate::icons::{self, Symbol};
use crate::language::Words;
use crate::preferences::ViewOptions;
use crate::search::Place;
use crate::theme::Palette;
use crate::viewer::takes_keys;

pub struct TextView {
    text: String,
    /// The places of the lines in the text, and the state in which each one starts.
    lines: Vec<(Range<usize>, LineState)>,
    language: Language,
    search: String,
    searched: String,
    matches: Vec<usize>,
    current: usize,
    is_searching: bool,
    scroll_to: Option<usize>,
    /// A line and the bytes in it which another part of the window has found
    marked: Option<(usize, Range<usize>)>,
    /// The number of the letter which has to be visible after scrolling
    column: Option<usize>,
    selection: Option<(usize, usize)>,
    longest: usize,
}

/// Lines with embedded data can have millions of characters.
const MAX_LINE: usize = 3000;

impl TextView {
    pub fn new(text: String, language: Language) -> Self {
        let mut lines = Vec::new();
        let mut state = LineState::Normal;
        let mut start = 0;
        let has_state = matches!(language, Language::CSharp | Language::Shader);
        let mut longest = 0;
        for line in text.split('\n') {
            let content = line.strip_suffix('\r').unwrap_or(line);
            lines.push((start..start + content.len(), state));
            longest = longest.max(content.len().min(MAX_LINE));
            if has_state {
                state = highlight(content, language, state).1;
            }
            start += line.len() + 1;
        }
        if lines.len() > 1 && lines.last().is_some_and(|(range, _)| range.is_empty()) {
            lines.pop();
        }
        Self {
            text,
            lines,
            language,
            search: String::new(),
            searched: String::new(),
            matches: Vec::new(),
            current: 0,
            is_searching: false,
            scroll_to: None,
            marked: None,
            column: None,
            selection: None,
            longest,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Opens the field for searching.
    #[cfg(feature = "screenshots")]
    pub fn show_line(&mut self, line: usize) {
        self.scroll_to = Some(line);
    }

    pub fn start_search(&mut self) {
        self.is_searching = true;
    }

    /// Shows and marks a place which was found in the content.
    pub fn mark(&mut self, place: &Place) {
        let found = &place.preview[place.marked.clone()];
        let text = |line: usize| &self.text[self.lines[line].0.clone()];
        // The preview has no spaces before the text.
        let is_there = |rest: &str| rest.starts_with(found) || rest.trim_start().starts_with(found);
        let is_same = place.line < self.lines.len() && text(place.line).get(place.range.start..).is_some_and(is_there);
        let (line, range) = if is_same {
            (place.line, place.range.clone())
        } else {
            // Scripts get more members when other ones need them, so the place can be in another line now.
            let others = (0..self.lines.len()).filter_map(|line| Some((line, text(line).find(found)?)));
            let Some((line, start)) = others.min_by_key(|&(line, _)| line.abs_diff(place.line)) else { return };
            (line, start..start + found.len())
        };
        self.column = Some(text(line)[..range.start].chars().count().min(self.longest));
        self.scroll_to = Some(line);
        self.selection = None;
        self.marked = Some((line, range));
    }

    fn find(&mut self) {
        self.searched = self.search.clone();
        self.matches.clear();
        self.current = 0;
        let wanted = self.search.to_lowercase();
        if wanted.is_empty() {
            return;
        }
        let text = &self.text;
        self.matches = (0..self.lines.len()).filter(|&line| text[self.lines[line].0.clone()].to_lowercase().contains(&wanted)).collect();
        self.scroll_to = self.matches.first().copied();
    }

    fn move_match(&mut self, step: isize) {
        if !self.matches.is_empty() {
            self.current = (self.current as isize + step).rem_euclid(self.matches.len() as isize) as usize;
            self.scroll_to = Some(self.matches[self.current]);
        }
    }

    fn selected_text(&self) -> Option<&str> {
        let (a, b) = self.selection?;
        Some(&self.text[self.lines[a.min(b)].0.start..self.lines[a.max(b)].0.end])
    }

    fn show_search(&mut self, ui: &mut Ui, words: Words) {
        ui.horizontal(|ui| {
            let field =
                egui::TextEdit::singleline(&mut self.search).hint_text(words.pick("Find in file", "Tìm trong file")).desired_width(260.0);
            let response = ui.add(field);
            if self.searched.is_empty() && self.search.is_empty() {
                response.request_focus();
            }
            if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.move_match(if ui.input(|i| i.modifiers.shift) { -1 } else { 1 });
                response.request_focus();
            }
            if self.search != self.searched {
                self.find();
            }
            if icons::button(ui, Symbol::Up, "Shift+Enter").clicked() {
                self.move_match(-1);
            }
            if icons::button(ui, Symbol::Down, "Enter").clicked() {
                self.move_match(1);
            }
            let count = self.matches.len();
            let text = match (self.search.is_empty(), count) {
                (true, _) => String::new(),
                (_, 0) => words.pick("No results", "Không có kết quả").to_owned(),
                _ => format!("{} / {count}", self.current + 1),
            };
            ui.weak(text);
            if icons::button(ui, Symbol::Close, "Esc").clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                self.is_searching = false;
                self.search.clear();
                self.find();
            }
        });
        ui.add_space(4.0);
    }

    pub fn show(&mut self, ui: &mut Ui, palette: &Palette, words: Words, options: &ViewOptions) {
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F)) {
            self.is_searching = true;
        }
        if self.is_searching {
            self.show_search(ui, words);
        }
        let font = FontId::monospace(options.code_size);
        let (width, height) = ui.ctx().fonts_mut(|f| (f.glyph_width(&font, '0'), f.row_height(&font) + 3.0));
        let numbers = if options.has_line_numbers { width * (self.lines.len().to_string().len().max(3) as f32) + 28.0 } else { 6.0 };
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let mut area = egui::ScrollArea::both().auto_shrink(false).id_salt("text");
        if let Some(line) = self.scroll_to.take() {
            area = area.vertical_scroll_offset((line as f32 * height - ui.available_height() / 2.0).max(0.0));
            if let Some(column) = self.column.take() {
                let (x, visible) = (numbers + width * column as f32, ui.available_width());
                area = area.horizontal_scroll_offset(if x > visible * 0.8 { x - visible / 2.0 } else { 0.0 });
            }
        }
        let content_width = numbers + 20.0 + width * self.longest as f32;
        let mut hovered_line = None;
        area.show_rows(ui, height, self.lines.len(), |ui, range| {
            let visible = ui.clip_rect();
            for line in range {
                let size = vec2(content_width.max(ui.available_width()), height);
                let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
                let painter = ui.painter();
                let is_selected = self.selection.is_some_and(|(a, b)| (a.min(b)..=a.max(b)).contains(&line));
                let is_match = self.matches.binary_search(&line).is_ok();
                if is_selected || is_match {
                    let is_current = is_match && self.matches.get(self.current) == Some(&line);
                    let color = if is_selected {
                        palette.selection
                    } else {
                        palette.match_background.gamma_multiply(if is_current { 1.0 } else { 0.45 })
                    };
                    painter.rect_filled(rect, 0.0, color);
                }
                let job = self.layout(line, &font, palette);
                let galley = painter.layout_job(job);
                if let Some((_, range)) = self.marked.as_ref().filter(|marked| marked.0 == line) {
                    let text = &self.text[self.lines[line].0.clone()];
                    let x = |byte: usize| {
                        let letters = text.get(..byte).unwrap_or(text).chars().count();
                        galley.pos_from_cursor(CCursor::new(letters)).left() + rect.left() + numbers
                    };
                    let place = Rect::from_x_y_ranges(x(range.start)..=x(range.end), rect.y_range());
                    painter.rect_filled(rect, 0.0, palette.hover);
                    painter.rect_filled(place, 2.0, palette.match_background);
                }
                painter.galley(pos2(rect.left() + numbers, rect.top() + 1.5), galley, palette.text);
                if options.has_line_numbers {
                    // The numbers stay in place when the text is moved to the side.
                    let left = visible.left();
                    let gutter = Rect::from_min_max(pos2(left, rect.top()), pos2(left + numbers - 12.0, rect.bottom()));
                    painter.rect_filled(gutter, 0.0, palette.background);
                    let number_color = if is_selected { palette.text } else { palette.muted };
                    painter.text(
                        pos2(gutter.right() - 8.0, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        line + 1,
                        FontId::monospace(options.code_size - 1.0),
                        number_color,
                    );
                }
                if ui.rect_contains_pointer(rect) {
                    hovered_line = Some(line);
                }
                if response.clicked() || response.drag_started() {
                    response.request_focus();
                    self.marked = None;
                    let is_extended = ui.input(|i| i.modifiers.shift);
                    self.selection = match self.selection {
                        Some((start, _)) if is_extended => Some((start, line)),
                        Some((start, end)) if response.clicked() && start == line && end == line => None,
                        _ => Some((line, line)),
                    };
                }
                response.context_menu(|ui| {
                    if ui.button(words.pick("Copy selected lines", "Chép các dòng đã chọn")).clicked() {
                        let text = self.selected_text().unwrap_or_else(|| &self.text[self.lines[line].0.clone()]);
                        ui.ctx().copy_text(text.to_owned());
                        ui.close();
                    }
                    if ui.button(words.pick("Copy everything", "Chép toàn bộ")).clicked() {
                        ui.ctx().copy_text(self.text.clone());
                        ui.close();
                    }
                });
            }
        });
        let is_dragging = ui.input(|i| i.pointer.primary_down() && i.pointer.is_decidedly_dragging());
        if let (true, Some(line), Some((start, _))) = (is_dragging, hovered_line, self.selection) {
            self.selection = Some((start, line));
        }
        if takes_keys(ui) {
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::A)) {
                self.selection = Some((0, self.lines.len() - 1));
            }
            let wants_copy = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)));
            if let (true, Some(text)) = (wants_copy, self.selected_text()) {
                ui.ctx().copy_text(text.to_owned());
            }
        }
    }

    fn layout(&self, line: usize, font: &FontId, palette: &Palette) -> LayoutJob {
        let (range, state) = &self.lines[line];
        let full = &self.text[range.clone()];
        let text = shortened(full);
        let format = |color: Color32| TextFormat { font_id: font.clone(), color, valign: Align::Center, ..Default::default() };
        let mut job = LayoutJob { break_on_newline: false, ..Default::default() };
        job.wrap.max_width = f32::INFINITY;
        let mut position = 0;
        for (range, token) in highlight(text, self.language, *state).0 {
            if range.start > position {
                job.append(&text[position..range.start], 0.0, format(palette.text));
            }
            job.append(&text[range.clone()], 0.0, format(token_color(token, palette)));
            position = range.end;
        }
        job.append(&text[position..], 0.0, format(palette.text));
        if text.len() < full.len() {
            job.append(&format!(" … +{}", full.len() - text.len()), 0.0, format(palette.muted));
        }
        job
    }
}

fn shortened(text: &str) -> &str {
    if text.len() <= MAX_LINE {
        return text;
    }
    let end = (0..=MAX_LINE).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
    &text[..end]
}

fn token_color(token: Token, palette: &Palette) -> Color32 {
    let colors = &palette.code;
    match token {
        Token::Keyword => colors.keyword,
        Token::Type => colors.type_name,
        Token::String => colors.string,
        Token::Number => colors.number,
        Token::Comment => colors.comment,
        Token::Function => colors.function,
        Token::Key => colors.key,
    }
}

/// Shows bytes as numbers and letters.
pub struct HexView {
    data: ripper_core::io::Bytes,
}

impl HexView {
    pub fn new(data: ripper_core::io::Bytes) -> Self {
        Self { data }
    }

    pub fn show(&self, ui: &mut Ui, palette: &Palette, letter_size: f32) {
        let font = FontId::monospace(letter_size);
        let height = ui.ctx().fonts_mut(|f| f.row_height(&font)) + 3.0;
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        egui::ScrollArea::both().auto_shrink(false).id_salt("bytes").show_rows(ui, height, self.data.len().div_ceil(16), |ui, range| {
            for row in range {
                let bytes = &self.data[row * 16..(row * 16 + 16).min(self.data.len())];
                let mut numbers = String::new();
                for index in 0..16 {
                    numbers += &bytes.get(index).map_or("   ".to_owned(), |b| format!("{b:02x} "));
                    if index == 7 {
                        numbers.push(' ');
                    }
                }
                let letters: String = bytes.iter().map(|&b| if (32..127).contains(&b) { b.into() } else { '·' }).collect();
                let mut job = LayoutJob::default();
                for (text, color) in [
                    (format!(" {:08x}   ", row * 16), palette.muted),
                    (numbers, palette.text),
                    (format!("  {letters}"), palette.code.string),
                ] {
                    job.append(&text, 0.0, TextFormat { font_id: font.clone(), color, ..Default::default() });
                }
                ui.add(egui::Label::new(job).extend());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_have_no_line_ends() {
        let view = TextView::new("a\r\nb\n\nc\n".to_owned(), Language::Plain);
        let lines: Vec<&str> = view.lines.iter().map(|(r, _)| &view.text[r.clone()]).collect();
        assert_eq!(lines, ["a", "b", "", "c"]);
    }

    #[test]
    fn places_are_found_again_after_changes() {
        let mut view = TextView::new("int b;\nint a;\n\n\n  int b;".to_owned(), Language::Plain);
        let mut mark = |line, start: usize| {
            view.mark(&Place { line, range: start..start + 1, preview: "b".to_owned(), marked: 0..1 });
            view.marked.clone()
        };
        assert_eq!(mark(0, 4), Some((0, 4..5)));
        assert_eq!(mark(3, 4), Some((4, 6..7)));
        assert_eq!(mark(90, 4), Some((4, 6..7)));
        view.mark(&Place { line: 1, range: 0..1, preview: "x".to_owned(), marked: 0..1 });
        assert_eq!(view.marked, Some((4, 6..7)));
    }

    #[test]
    fn searching_finds_lines_and_goes_around() {
        let mut view = TextView::new("One\ntwo\nONE two".to_owned(), Language::Plain);
        view.search = "one".to_owned();
        view.find();
        assert_eq!(view.matches, [0, 2]);
        view.move_match(-1);
        assert_eq!(view.scroll_to, Some(2));
    }
}
