//! The window with the tree of files on the left and the content of the selected one on the right.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Align, Align2, Color32, FontId, Id, Layout, RichText, Sense, Stroke, Ui, vec2};
use ripper_core::Progress;
use ripper_core::options::OpenOptions;
use ripper_core::project::Project;

use crate::device_window::{self, DeviceWindow};
use crate::export_window::{ExportWindow, kind_name};
use crate::icons::{self, Activity, Symbol};
use crate::language::{Words, number};
use crate::preferences::{KINDS, Preferences, ViewOptions};
use crate::remote_window::{self, RemoteWindow, count_missing};
use crate::search_panel::{SearchAction, SearchPanel};
use crate::settings_window::{Outcome, Page, SettingsWindow};
use crate::theme::{self, Palette};
use crate::tree::{ROOT, Tree, TreeAction, TreeTexts, kind_counts};
use crate::update::{self, Updater};
use crate::viewer::FileView;
use crate::viewer::audio::Speaker;

pub struct App {
    preferences: Preferences,
    /// The preferences in the file, which is written when they have changed
    saved: Preferences,
    opened: Option<Opened>,
    loading: Option<Loading>,
    error: Option<String>,
    export: Option<ExportWindow>,
    settings: Option<SettingsWindow>,
    device: Option<DeviceWindow>,
    remote: Option<RemoteWindow>,
    speaker: Speaker,
    updater: Updater,
}

/// A game which is shown.
struct Opened {
    name: String,
    paths: Vec<PathBuf>,
    options: OpenOptions,
    project: Arc<Project>,
    /// Why there are no scripts
    code_error: Option<String>,
    /// Addresses in the code which may be the server of the game
    servers: Vec<String>,
    /// How many bundles are only on the server of the game
    missing_bundles: usize,
    tree: Tree,
    view: Option<FileView>,
    history: Vec<usize>,
    /// The place in the history, which is not at the end after going back.
    place: usize,
    /// What is at the left side of the window
    activity: Activity,
    search: SearchPanel,
}

struct Loading {
    paths: Vec<PathBuf>,
    options: OpenOptions,
    progress: Progress,
    receiver: Receiver<Result<(ripper_code::Opened, Tree), String>>,
    /// Whether the user has just downloaded the bundles of the game, so they are not shown again
    has_downloads: bool,
}

impl App {
    pub fn new(ctx: &egui::Context, paths: Vec<PathBuf>) -> Self {
        let preferences = Preferences::load();
        theme::set_fonts(ctx);
        theme::set_styles(ctx);
        set_theme(ctx, preferences.is_dark);
        ctx.set_zoom_factor(preferences.zoom);
        let last = preferences.recent.first().filter(|paths| preferences.reopens_last && paths.iter().all(|p| p.exists())).cloned();
        let paths = if paths.is_empty() { last.unwrap_or_default() } else { paths };
        let mut app = Self {
            saved: preferences.clone(),
            preferences,
            opened: None,
            loading: None,
            error: None,
            export: None,
            settings: None,
            device: None,
            remote: None,
            speaker: Speaker::default(),
            updater: Updater::new(),
        };
        if app.preferences.checks_updates {
            app.updater.check(ctx);
        }
        if !paths.is_empty() {
            app.open(ctx, paths);
        }
        app
    }

    fn open(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if let Some(loading) = &self.loading {
            loading.progress.cancel();
        }
        let (sender, receiver) = channel();
        let progress = Progress::default();
        let (options, threads) = (self.preferences.open.clone(), self.preferences.threads);
        // The editor is chosen for exporting, but its packages already matter here.
        let thread_options = OpenOptions { editor: self.preferences.export.editor.clone(), ..options.clone() };
        let (thread_paths, thread_progress, ctx) = (paths.clone(), progress.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = Preferences::with_threads(threads, || load(&thread_paths, &thread_options, &thread_progress));
            let _ = sender.send(result.map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        self.error = None;
        self.loading = Some(Loading { paths, options, progress, receiver, has_downloads: false });
    }

    /// Selects a file or folder. An empty path means the whole project. `export`, `settings`, `android` and `remote` open those
    /// windows, `exported` shows the end of an export, and
    /// `filter` shows only one kind of files. `update` shows a version which does not exist, `download` installs a real one,
    /// and `restart` starts it. `search:` with a text finds it, and `result` opens a row of the results.
    #[cfg(feature = "screenshots")]
    pub fn go_to(&mut self, ctx: &egui::Context, path: &str, tab: usize) -> bool {
        match path {
            "update" => self.updater.state = update::State::Available(update::Release::example()),
            // These are the buttons for a real new version.
            "download" => self.updater.download(ctx),
            "restart" => self.restart(ctx),
            _ => {}
        }
        if matches!(path, "update" | "download" | "restart") {
            return true;
        }
        if path == "android" {
            self.device = Some(DeviceWindow::new(ctx));
            return true;
        }
        if path == "remote" {
            self.show_remote();
            return self.remote.is_some();
        }
        if path == "settings" {
            self.settings = Some(SettingsWindow::new(Page::ALL[tab.min(Page::ALL.len() - 1)], &self.preferences));
            return true;
        }
        let Some(opened) = &mut self.opened else { return false };
        if path == "filter" {
            opened.tree.kinds = vec![KINDS[tab.min(KINDS.len() - 1)].0];
            return true;
        }
        if let Some(text) = path.strip_prefix("search:") {
            opened.activity = Activity::Search;
            opened.search.look_for(text, tab);
            return true;
        }
        if path == "result" {
            let action = opened.search.choose(tab);
            action.into_iter().for_each(|action| opened.follow(action));
            return true;
        }
        if matches!(path, "export" | "exported") {
            self.start_export(ROOT);
            if let Some(window) = self.export.as_mut().filter(|_| path == "exported") {
                window.show_example(tab);
            }
            return true;
        }
        let Some(node) = opened.tree.node_with_path(path) else { return false };
        opened.select(node);
        opened.tree.reveal(node);
        if let Some(view) = &mut opened.view {
            view.tab = view.tabs[tab.min(view.tabs.len() - 1)];
        }
        true
    }

    #[cfg(feature = "screenshots")]
    pub fn show_line(&mut self, line: usize) {
        if let Some(view) = self.opened.as_mut().and_then(|opened| opened.view.as_mut()) {
            view.show_line(line);
        }
    }

    #[cfg(feature = "screenshots")]
    pub fn is_loading(&self) -> bool {
        self.loading.is_some()
            || self.updater.is_waiting()
            || self.device.as_ref().is_some_and(DeviceWindow::is_waiting)
            || self.remote.as_ref().is_some_and(RemoteWindow::is_waiting)
            || self.opened.as_ref().is_some_and(|opened| opened.search.is_running())
    }

    fn receive(&mut self) {
        let Some(result) = self.loading.as_ref().and_then(|l| l.receiver.try_recv().ok()) else { return };
        let Some(loading) = self.loading.take() else { return };
        match result {
            Ok((ripper_code::Opened { project, code_error, servers }, tree)) => {
                let name = loading.paths.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.preferences.add_recent(loading.paths.clone());
                let code_error = code_error.map(|e| e.to_string());
                let missing_bundles = count_missing(&project.game.remote);
                (self.export, self.remote) = (None, None);
                self.opened = Some(Opened {
                    name,
                    paths: loading.paths,
                    options: loading.options,
                    project: Arc::new(project),
                    code_error,
                    servers,
                    missing_bundles,
                    tree,
                    view: None,
                    history: vec![ROOT],
                    place: 0,
                    activity: Activity::Files,
                    search: SearchPanel::default(),
                });
                if missing_bundles > 0 && self.preferences.shows_remote && !loading.has_downloads {
                    self.show_remote();
                }
            }
            Err(_) if loading.progress.is_cancelled() => {}
            Err(error) => self.error = Some(error),
        }
    }

    fn choose_files(&mut self, ctx: &egui::Context) {
        if let Some(paths) = rfd::FileDialog::new().pick_files() {
            self.open(ctx, paths);
        }
    }

    fn choose_folder(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new().pick_folder() {
            self.open(ctx, vec![path]);
        }
    }

    fn start_export(&mut self, node: usize) {
        if let Some(opened) = &self.opened {
            let files = opened.tree.files_below(node);
            self.export = Some(ExportWindow::new(
                &opened.project,
                opened.tree.nodes[node].path.clone(),
                files,
                &opened.tree.kinds,
                &self.preferences,
            ));
        }
    }

    /// Shows which bundles are on the server of the game.
    fn show_remote(&mut self) {
        if let Some(opened) = &self.opened {
            let remote = opened.project.game.remote.clone();
            self.remote = Some(RemoteWindow::new(remote, opened.servers.clone(), &opened.name, opened.paths.clone(), &self.preferences));
        }
    }

    fn show_settings(&mut self, page: Page) {
        self.settings = Some(SettingsWindow::new(page, &self.preferences));
    }

    /// Shows the windows over the content.
    fn show_windows(&mut self, ctx: &egui::Context, palette: &Palette) {
        if let (Some(window), Some(opened)) = (&mut self.export, &self.opened) {
            let is_open = window.show(ctx, &opened.project, &mut self.preferences, palette);
            let wants_settings = std::mem::take(&mut window.wants_settings);
            if !is_open {
                self.export = None;
            }
            if wants_settings {
                self.show_settings(Page::Exporting);
            }
        }
        if let Some(window) = &mut self.remote {
            match window.show(ctx, &mut self.preferences, palette) {
                remote_window::Outcome::Stay => {}
                remote_window::Outcome::Close => self.remote = None,
                remote_window::Outcome::Open(folder) => {
                    let paths = window.paths_with(folder);
                    self.remote = None;
                    self.open(ctx, paths);
                    if let Some(loading) = &mut self.loading {
                        loading.has_downloads = true;
                    }
                }
            }
        }
        if let Some(window) = &mut self.device {
            match window.show(ctx, &mut self.preferences, palette) {
                device_window::Outcome::Stay => {}
                device_window::Outcome::Close => self.device = None,
                device_window::Outcome::Open(folder) => {
                    self.device = None;
                    self.open(ctx, vec![folder]);
                }
            }
        }
        if let Some(window) = &mut self.settings {
            let used = self.opened.as_ref().map(|opened| &opened.options);
            let outcome = window.show(ctx, &mut self.preferences, &mut self.updater, used, palette);
            if outcome != Outcome::Stay {
                self.settings = None;
            }
            if let (Outcome::OpenAgain, Some(opened)) = (outcome, &self.opened) {
                self.open(ctx, opened.paths.clone());
            }
            if outcome == Outcome::Restart {
                self.restart(ctx);
            }
        }
    }

    /// Starts the new version with the same game, and closes this one.
    fn restart(&mut self, ctx: &egui::Context) {
        let paths = self.opened.as_ref().map(|opened| opened.paths.clone()).unwrap_or_default();
        if self.updater.restart(&paths) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.show_settings(Page::Updates);
        }
    }

    /// Uses the preferences which have changed, and saves them when the mouse button is released.
    fn apply_preferences(&mut self, ctx: &egui::Context) {
        if self.preferences == self.saved {
            // The size can also be changed with keys.
            self.preferences.zoom = ctx.zoom_factor();
        }
        if self.preferences == self.saved || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        set_theme(ctx, self.preferences.is_dark);
        ctx.set_zoom_factor(self.preferences.zoom);
        self.preferences.save();
        self.saved = self.preferences.clone();
    }

    fn show_top(&mut self, ui: &mut Ui, palette: &Palette) {
        let words = self.preferences.words;
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.set_min_height(32.0);
            icons::logo(ui, 26.0);
            ui.label(RichText::new("RustRipper").size(16.0).strong().color(palette.strong));
            ui.add_space(8.0);
            if ui.button(words.pick("Open file…", "Mở file…")).on_hover_text("Ctrl+O").clicked() {
                self.choose_files(&ctx);
            }
            if ui.button(words.pick("Open folder…", "Mở thư mục…")).on_hover_text("Ctrl+Shift+O").clicked() {
                self.choose_folder(&ctx);
            }
            if ui.button("Android…").on_hover_text(words.pick("Get a game from a device", "Lấy game từ máy Android")).clicked() {
                self.device = Some(DeviceWindow::new(&ctx));
            }
            if !self.preferences.recent.is_empty() {
                ui.menu_button(words.pick("Recent", "Gần đây"), |ui| {
                    if let Some(paths) = self.show_recent(ui) {
                        self.open(&ctx, paths);
                        ui.close();
                    }
                });
            }
            if self.opened.is_some() {
                let button = egui::Button::new(RichText::new(words.pick("Export…", "Xuất…")).color(Color32::WHITE)).fill(palette.accent);
                if ui.add(button).on_hover_text("Ctrl+E").clicked() {
                    self.start_export(ROOT);
                }
                let hint = words.pick("Download the bundles which the game loads from its server", "Tải các bundle mà game lấy từ server");
                if ui.button("Server…").on_hover_text(hint).clicked() {
                    self.show_remote();
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::button(ui, Symbol::Gear, words.pick("Settings (Ctrl+,)", "Cài đặt (Ctrl+,)")).clicked() {
                    self.show_settings(Page::General);
                }
                let is_dark = ui.visuals().dark_mode;
                if icons::button(ui, if is_dark { Symbol::Sun } else { Symbol::Moon }, words.pick("Light or dark", "Sáng hoặc tối"))
                    .clicked()
                {
                    self.preferences.is_dark = Some(!is_dark);
                }
                let other = words.pick(Words::Vietnamese, Words::English);
                if ui.button(words.pick("Tiếng Việt", "English")).clicked() {
                    self.preferences.words = other;
                }
                let text = match &self.updater.state {
                    update::State::Available(new) => Some(format!("{} {}", words.pick("New version", "Có bản mới"), new.version)),
                    update::State::Installed(_) => Some(words.pick("Start again to update", "Khởi động lại để cập nhật").to_owned()),
                    _ => None,
                };
                if let Some(text) = text {
                    let button = egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(palette.accent);
                    if ui.add(button).clicked() {
                        self.show_settings(Page::Updates);
                    }
                }
            });
        });
    }

    fn show_recent(&self, ui: &mut Ui) -> Option<Vec<PathBuf>> {
        let mut result = None;
        for paths in &self.preferences.recent {
            let Some(first) = paths.first() else { continue };
            let more = if paths.len() > 1 { format!(" (+{})", paths.len() - 1) } else { String::new() };
            if ui.add(egui::Button::new(format!("{}{more}", first.display())).truncate()).clicked() {
                result = Some(paths.clone());
            }
        }
        result
    }

    fn show_welcome(&mut self, ui: &mut Ui, palette: &Palette) {
        let words = self.preferences.words;
        let ctx = ui.ctx().clone();
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.09).max(12.0));
            ui.set_max_width(620.0);
            icons::logo(ui, 92.0);
            ui.add_space(4.0);
            ui.label(RichText::new("RustRipper").size(26.0).strong().color(palette.strong));
            ui.label(RichText::new(words.pick("Look into Unity games", "Xem bên trong game Unity")).color(palette.muted));
            ui.add_space(18.0);
            let (rect, _) = ui.allocate_exact_size(vec2(620.0, 210.0), Sense::hover());
            let is_target = ctx.input(|i| !i.raw.hovered_files.is_empty());
            let (fill, border) = if is_target { (palette.selection, palette.accent) } else { (palette.panel, palette.border) };
            ui.painter().rect(rect, 12.0, fill, Stroke::new(1.5, border), egui::StrokeKind::Inside);
            icons::folder(ui.painter(), egui::Rect::from_center_size(rect.center() - vec2(0.0, 42.0), vec2(56.0, 56.0)), true, palette);
            let title = words.pick("Drop a game here", "Thả game vào đây");
            ui.painter().text(rect.center() + vec2(0.0, 16.0), Align2::CENTER_CENTER, title, FontId::proportional(20.0), palette.strong);
            let hint = words.pick(
                "A game folder, APK, XAPK, OBB, IPA, asset bundle or .assets file",
                "Thư mục game, APK, XAPK, OBB, IPA, asset bundle hoặc file .assets",
            );
            ui.painter().text(rect.center() + vec2(0.0, 44.0), Align2::CENTER_CENTER, hint, FontId::proportional(13.0), palette.muted);
            ui.add_space(12.0);
            let text = RichText::new(words.pick("Get a game from an Android device…", "Lấy game từ máy Android…")).size(14.0);
            if ui.add(egui::Button::new(text).min_size(vec2(280.0, 32.0))).clicked() {
                self.device = Some(DeviceWindow::new(&ctx));
            }
            ui.add_space(12.0);
            if let Some(error) = &self.error {
                ui.colored_label(palette.error, error);
                ui.add_space(8.0);
            }
            if !self.preferences.recent.is_empty() {
                ui.label(RichText::new(words.pick("Recent", "Gần đây")).strong());
                if let Some(paths) = self.show_recent(ui) {
                    self.open(&ctx, paths);
                }
            }
        });
    }

    fn show_loading(&mut self, ui: &mut Ui) {
        let words = self.preferences.words;
        let Some(loading) = &self.loading else { return };
        let (step, part) = loading.progress.state();
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.35);
            ui.spinner();
            ui.add_space(8.0);
            ui.label(translated_step(&step, words));
            if let Some(part) = part {
                ui.add(egui::ProgressBar::new(part).desired_width(320.0));
            }
            ui.add_space(8.0);
            if ui.button(words.pick("Cancel", "Hủy")).clicked() {
                loading.progress.cancel();
            }
        });
        ui.ctx().request_repaint_after_secs(0.05);
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let pressed = |modifiers, key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::O) {
            self.choose_folder(ctx);
        } else if pressed(Modifiers::COMMAND, Key::O) {
            self.choose_files(ctx);
        }
        // Keys with Shift come first, because the others also accept it.
        if let Some(opened) = &mut self.opened {
            if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::F) {
                opened.activity = Activity::Search;
                opened.search.focus();
            }
            if pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::E) || ctx.input(|i| i.modifiers.command && i.key_pressed(Key::P)) {
                opened.activity = Activity::Files;
            }
        }
        if pressed(Modifiers::COMMAND, Key::E) && self.export.is_none() {
            self.start_export(ROOT);
        }
        if pressed(Modifiers::COMMAND, Key::Comma) {
            self.show_settings(Page::General);
        }
        if let Some(opened) = &mut self.opened {
            if pressed(Modifiers::ALT, Key::ArrowLeft) || ctx.input(|i| i.pointer.button_clicked(egui::PointerButton::Extra1)) {
                opened.go(-1);
            }
            if pressed(Modifiers::ALT, Key::ArrowRight) || ctx.input(|i| i.pointer.button_clicked(egui::PointerButton::Extra2)) {
                opened.go(1);
            }
        }
    }
}

fn set_theme(ctx: &egui::Context, is_dark: Option<bool>) {
    ctx.set_theme(match is_dark {
        Some(true) => egui::ThemePreference::Dark,
        Some(false) => egui::ThemePreference::Light,
        None => egui::ThemePreference::System,
    });
}

fn load(paths: &[PathBuf], options: &OpenOptions, progress: &Progress) -> ripper_core::io::Result<(ripper_code::Opened, Tree)> {
    let opened = ripper_code::open(paths, options, progress)?;
    let tree = Tree::new(&opened.project);
    Ok((opened, tree))
}

fn translated_step(step: &str, words: Words) -> String {
    let vietnamese = match step {
        "Reading files" => "Đang đọc file",
        "Opening encrypted files" => "Đang mở file mã hóa",
        "Searching for the key of encrypted files" => "Đang tìm khóa của file mã hóa",
        "Reading code" => "Đang đọc mã nguồn",
        "Reading objects" => "Đang đọc đối tượng",
        "Arranging files" => "Đang sắp xếp file",
        "" => "Đang mở",
        _ => step,
    };
    words.pick(if step.is_empty() { "Opening" } else { step }, vietnamese).to_owned()
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let palette = theme::palette(&ctx);
        self.receive();
        self.updater.receive();
        self.apply_preferences(&ctx);
        if self.settings.is_none() && self.device.is_none() && self.remote.is_none() {
            self.handle_shortcuts(&ctx);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.open(&ctx, dropped);
        }
        let frame = |fill| egui::Frame::NONE.fill(fill).inner_margin(egui::Margin::symmetric(12, 6));
        egui::Panel::top("top").frame(frame(palette.panel)).show(ui, |ui| self.show_top(ui, palette));
        if self.loading.is_some() || self.opened.is_none() {
            egui::CentralPanel::default()
                .show(ui, |ui| if self.loading.is_some() { self.show_loading(ui) } else { self.show_welcome(ui, palette) });
            self.show_windows(&ctx, palette);
            return;
        }
        let words = self.preferences.words;
        let Some(opened) = &mut self.opened else { return };
        egui::Panel::bottom("status").frame(frame(palette.panel)).show(ui, |ui| opened.show_status(ui, palette, words, &mut self.error));
        let mut exported = None;
        let edge = egui::Frame::NONE.fill(palette.panel);
        egui::Panel::left("activities")
            .resizable(false)
            .exact_size(44.0)
            .frame(edge)
            .show(ui, |ui| opened.show_activities(ui, palette, words));
        let threads = self.preferences.threads;
        let side = egui::Frame::NONE.fill(palette.background).inner_margin(egui::Margin { left: 4, right: 0, top: 8, bottom: 0 });
        egui::Panel::left("tree").resizable(true).default_size(340.0).size_range(200.0..=900.0).frame(side).show(ui, |ui| {
            // Both parts can have fields with the same position.
            ui.push_id(opened.activity as u8, |ui| match opened.activity {
                Activity::Files => exported = opened.show_tree(ui, palette, words),
                Activity::Search => {
                    let action = opened.search.show(ui, &opened.project, palette, words, threads);
                    action.into_iter().for_each(|action| opened.follow(action));
                }
            });
        });
        let center = egui::Frame::NONE.fill(palette.background).inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 8 });
        egui::CentralPanel::default()
            .frame(center)
            .show(ui, |ui| exported = opened.show_content(ui, palette, words, &mut self.preferences.view, &mut self.speaker).or(exported));
        if let Some(node) = exported {
            self.start_export(node);
        }
        self.show_windows(&ctx, palette);
    }
}

impl Opened {
    fn select(&mut self, node: usize) {
        if self.history[self.place] != node {
            self.history.truncate(self.place + 1);
            self.history.push(node);
            self.place += 1;
        }
        self.show_node(node);
    }

    /// Goes back or forward in the history.
    fn go(&mut self, step: isize) {
        let Some(place) = self.place.checked_add_signed(step).filter(|&p| p < self.history.len()) else { return };
        self.place = place;
        let node = self.history[place];
        self.show_node(node);
        self.tree.reveal(node);
    }

    fn show_node(&mut self, node: usize) {
        self.tree.selected = node;
        let file = self.tree.nodes[node].file;
        if self.view.as_ref().map(|v| v.file) != file {
            self.view = file.map(|file| FileView::new(&self.project, file));
        }
    }

    /// The buttons which choose what is beside them
    fn show_activities(&mut self, ui: &mut Ui, palette: &Palette, words: Words) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let activities = [
            (Activity::Files, words.pick("Explorer (Ctrl+Shift+E)", "Cây thư mục (Ctrl+Shift+E)")),
            (Activity::Search, words.pick("Search (Ctrl+Shift+F)", "Tìm kiếm (Ctrl+Shift+F)")),
        ];
        for (activity, hint) in activities {
            if icons::activity(ui, activity, hint, self.activity == activity, palette).clicked() {
                self.activity = activity;
                if activity == Activity::Search {
                    self.search.focus();
                }
            }
        }
    }

    /// Does what was chosen in the results of the search.
    fn follow(&mut self, action: SearchAction) {
        let (file, place) = match action {
            SearchAction::Open(file, place) => (file, place),
            SearchAction::Reveal(file) => {
                self.activity = Activity::Files;
                (file, None)
            }
        };
        let Some(node) = self.tree.node_with_file(file) else { return };
        self.select(node);
        self.tree.reveal(node);
        if let (Some(view), Some(place)) = (&mut self.view, place) {
            view.go_to(place);
        }
    }

    fn show_tree(&mut self, ui: &mut Ui, palette: &Palette, words: Words) -> Option<usize> {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let hint = words.pick("Go to file", "Tìm file");
            let width = ui.available_width() - 82.0;
            let field = ui.add(egui::TextEdit::singleline(&mut self.tree.filter).hint_text(hint).desired_width(width));
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::P)) {
                field.request_focus();
            }
            self.show_kind_filter(ui, palette, words);
            if self.tree.filter.is_empty() {
                if icons::button(ui, Symbol::CloseFolders, words.pick("Close all folders", "Đóng mọi thư mục")).clicked() {
                    self.tree.close_all();
                }
            } else if icons::button(ui, Symbol::Close, "").clicked() {
                self.tree.filter.clear();
                let selected = self.tree.selected;
                self.tree.reveal(selected);
            }
        });
        if self.tree.is_filtered() {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(8.0);
                ui.spacing_mut().button_padding = vec2(7.0, 2.0);
                ui.spacing_mut().interact_size.y = 20.0;
                ui.weak(format!("{} {}", number(self.tree.nodes[ROOT].count), words.pick("files", "file")));
                let mut removed = None;
                for &kind in &self.tree.kinds {
                    let text = RichText::new(format!("{} ×", kind_name(kind, words))).size(12.0);
                    if ui.button(text).on_hover_text(words.pick("Remove from the filter", "Bỏ khỏi bộ lọc")).clicked() {
                        removed = Some(kind);
                    }
                }
                self.tree.kinds.retain(|kind| Some(*kind) != removed);
            });
        }
        ui.add_space(4.0);
        let texts = TreeTexts {
            export_file: words.pick("Export this file…", "Xuất file này…"),
            export_folder: words.pick("Export this folder…", "Xuất thư mục này…"),
            copy_path: words.pick("Copy path", "Chép đường dẫn"),
        };
        match self.tree.show(ui, &self.project, palette, &texts)? {
            TreeAction::Select(node) => {
                self.select(node);
                None
            }
            TreeAction::Export(node) => Some(node),
        }
    }

    /// The button for choosing the kinds of files in the tree
    fn show_kind_filter(&mut self, ui: &mut Ui, palette: &Palette, words: Words) {
        let active = (!self.tree.kinds.is_empty()).then_some(palette.accent);
        let hint = words.pick("Filter by type of file", "Lọc theo loại file");
        let button = icons::toggle_button(ui, Symbol::Filter, hint, active);
        egui::Popup::menu(&button).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(230.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            let counts = self.tree.kind_counts();
            if ui.selectable_label(self.tree.kinds.is_empty(), words.pick("All types", "Mọi loại")).clicked() {
                self.tree.kinds.clear();
            }
            ui.add_space(4.0);
            for (kind, _) in KINDS {
                let Some(&count) = counts.get(&kind) else { continue };
                ui.horizontal(|ui| {
                    let mut is_wanted = self.tree.kinds.contains(&kind);
                    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::file(ui.painter(), rect, kind, palette);
                    if ui.checkbox(&mut is_wanted, kind_name(kind, words)).changed() {
                        self.tree.kinds.retain(|k| *k != kind);
                        if is_wanted {
                            self.tree.kinds.push(kind);
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| ui.weak(number(count)));
                });
            }
        });
    }

    /// The path of the selected file. Each folder in it can be opened.
    fn show_path(&mut self, ui: &mut Ui, palette: &Palette) {
        let mut parts = vec![self.tree.selected];
        while *parts.last().unwrap_or(&ROOT) != ROOT {
            parts.push(self.tree.nodes[parts[parts.len() - 1]].parent);
        }
        let mut target = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            for (index, &node) in parts.iter().rev().enumerate() {
                if index > 0 {
                    ui.weak("/");
                }
                let name = if node == ROOT { &self.name } else { &self.tree.nodes[node].name };
                let is_last = index + 1 == parts.len();
                let text = RichText::new(name).size(14.5);
                let text = if is_last { text.strong().color(palette.strong) } else { text.color(palette.accent) };
                let response = ui.add(egui::Label::new(text).sense(Sense::click()).selectable(false));
                if !is_last && response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    target = Some(node);
                }
            }
        });
        if let Some(node) = target {
            self.select(node);
            self.tree.reveal(node);
        }
    }

    fn show_content(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        words: Words,
        options: &mut ViewOptions,
        speaker: &mut Speaker,
    ) -> Option<usize> {
        self.show_path(ui, palette);
        ui.add_space(4.0);
        let Some(view) = &mut self.view else { return self.show_folder(ui, palette, words) };
        let mut exported = None;
        ui.horizontal(|ui| {
            for tab in view.tabs.clone() {
                if ui.selectable_label(view.tab == tab, tab.name(words)).clicked() {
                    view.tab = tab;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(words.pick("Export file…", "Xuất file…")).clicked() {
                    exported = Some(self.tree.selected);
                }
                if view.text().is_some() {
                    if ui.button(words.pick("Copy", "Chép")).clicked()
                        && let Some(text) = view.text()
                    {
                        ui.ctx().copy_text(text.to_owned());
                    }
                    if ui.button(words.pick("Find", "Tìm")).on_hover_text("Ctrl+F").clicked() {
                        view.start_search();
                    }
                }
            });
        });
        ui.separator();
        ui.push_id(view.file, |ui| view.show(ui, &self.project, palette, words, options, speaker));
        exported
    }

    /// Lists the content of a folder like websites for git.
    fn show_folder(&mut self, ui: &mut Ui, palette: &Palette, words: Words) -> Option<usize> {
        let folder = self.tree.selected;
        let node = &self.tree.nodes[folder];
        let mut exported = None;
        ui.horizontal(|ui| {
            ui.weak(format!("{} {}", number(node.count), words.pick("files", "file")));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(words.pick("Export folder…", "Xuất thư mục…")).clicked() {
                    exported = Some(folder);
                }
            });
        });
        ui.add_space(2.0);
        let mut target = None;
        const HEIGHT: f32 = 34.0;
        ui.spacing_mut().item_spacing.y = 0.0;
        let has_parent = folder != ROOT;
        let children = self.tree.shown_children(folder);
        let count = children.len() + usize::from(has_parent);
        egui::ScrollArea::vertical().auto_shrink(false).id_salt(("folder", folder)).show_rows(ui, HEIGHT, count, |ui, range| {
            for index in range {
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::click());
                let painter = ui.painter_at(rect);
                if response.hovered() {
                    painter.rect_filled(rect, 0.0, palette.hover);
                }
                painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, palette.border));
                let icon = egui::Rect::from_center_size(rect.left_center() + vec2(18.0, 0.0), vec2(17.0, 17.0));
                let child = if has_parent && index == 0 { node.parent } else { children[index - usize::from(has_parent)] };
                let (name, detail) = if has_parent && index == 0 {
                    icons::folder(&painter, icon, false, palette);
                    ("..", String::new())
                } else {
                    let entry = &self.tree.nodes[child];
                    match entry.file {
                        Some(file) => {
                            let kind = self.project.files[file].kind;
                            icons::file(&painter, icon, kind, palette);
                            (entry.name.as_str(), kind_name(kind, words).to_owned())
                        }
                        None => {
                            icons::folder(&painter, icon, false, palette);
                            (entry.name.as_str(), format!("{} {}", number(entry.count), words.pick("files", "file")))
                        }
                    }
                };
                painter.text(rect.left_center() + vec2(38.0, 0.0), Align2::LEFT_CENTER, name, FontId::proportional(13.5), palette.text);
                painter.text(
                    rect.right_center() - vec2(14.0, 0.0),
                    Align2::RIGHT_CENTER,
                    detail,
                    FontId::proportional(12.0),
                    palette.muted,
                );
                if response.clicked() {
                    target = Some(child);
                }
            }
        });
        if let Some(node) = target {
            self.select(node);
            self.tree.reveal(node);
        }
        exported
    }

    fn show_status(&self, ui: &mut Ui, palette: &Palette, words: Words, error: &mut Option<String>) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&self.name).size(12.0));
            ui.weak(RichText::new(format!("Unity {}", self.project.game.version)).size(12.0));
            ui.weak(RichText::new(format!("{} {}", number(self.project.files.len()), words.pick("files", "file"))).size(12.0));
            let game = &self.project.game;
            if !game.encryption.is_empty() {
                let count = game.encryption.iter().map(|(_, count)| count).sum();
                let text = format!("{} {}", number(count), words.pick("decrypted", "file đã giải mã"));
                let methods: Vec<String> = game.encryption.iter().take(30).map(|(method, count)| format!("{count}: {method}")).collect();
                ui.weak(RichText::new(text).size(12.0)).on_hover_text(methods.join("\n"));
            }
            if !game.problems.is_empty() {
                let text = format!("{} {}", number(game.problems.len()), words.pick("problems", "lỗi đọc file"));
                ui.label(RichText::new(text).size(12.0).color(palette.code.type_name))
                    .on_hover_text(game.problems.iter().take(30).map(String::as_str).collect::<Vec<_>>().join("\n"));
            }
            let missing = game.missing_files();
            if !missing.is_empty() {
                let text = format!("{} {}", missing.len(), words.pick("missing files", "file bị thiếu"));
                ui.label(RichText::new(text).size(12.0).color(palette.code.type_name))
                    .on_hover_text(missing.iter().take(30).copied().collect::<Vec<_>>().join("\n"));
            }
            if self.missing_bundles > 0 {
                let text = format!("{} {}", number(self.missing_bundles), words.pick("bundles on the server", "bundle trên server"));
                ui.label(RichText::new(text).size(12.0).color(palette.code.type_name));
            }
            if let Some(reason) = &self.code_error {
                let text = words.pick("no scripts", "không có script");
                ui.label(RichText::new(text).size(12.0).color(palette.code.type_name)).on_hover_text(reason);
            }
            if let Some(text) = error.clone()
                && ui.add(egui::Label::new(RichText::new(text).size(12.0).color(palette.error)).sense(Sense::click())).clicked()
            {
                *error = None;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let id = Id::unique("kinds").with((self.project.files.len(), words.code()));
                let text = ui.data_mut(|d| d.get_temp::<String>(id)).unwrap_or_else(|| {
                    let files: Vec<usize> = (0..self.project.files.len()).collect();
                    let counts = kind_counts(&self.project, &files);
                    let text: Vec<String> = counts
                        .iter()
                        .take(5)
                        .map(|(kind, count)| format!("{} {}", number(*count), kind_name(*kind, words).to_lowercase()))
                        .collect();
                    let text = text.join(" · ");
                    ui.data_mut(|d| d.insert_temp(id, text.clone()));
                    text
                });
                ui.weak(RichText::new(text).size(12.0));
            });
        });
    }
}
