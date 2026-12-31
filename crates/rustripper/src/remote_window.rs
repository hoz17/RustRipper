//! Shows the asset bundles which a game loads from its server, and downloads them. The game is opened together with them then.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Align, Color32, Id, Layout, Modal, RichText, ScrollArea, TextEdit, Ui, vec2};
use ripper_core::remote::{self, Remote, RemoteList, SERVER, Values, safe_path};

use crate::download::{Transfer, Wanted, fetch_files, fetch_list};
use crate::export_window::{choose_folder, open_folder};
use crate::language::{Words, number, size};
use crate::preferences::Preferences;
use crate::theme::Palette;

pub struct RemoteWindow {
    remote: Remote,
    /// Possible values for the address of the server
    servers: Vec<String>,
    values: Values,
    /// The addresses of the bundles which are not wanted
    excluded: HashSet<String>,
    filter: String,
    /// The address of a list which the game does not have
    address: String,
    /// The name of the game, which is the name of the folder for its files
    name: String,
    /// The paths with which the game was opened
    paths: Vec<PathBuf>,
    /// Says what the last search for a list has found.
    news: Option<Result<String, String>>,
    state: State,
}

enum State {
    Choosing,
    /// The number of the list which is replaced, or nothing for another list
    Looking(Option<usize>, Receiver<Result<RemoteList, String>>),
    Loading {
        transfer: Arc<Transfer>,
        receiver: Receiver<Vec<(String, String)>>,
        folder: PathBuf,
        count: usize,
        size: u64,
    },
    /// Some files could not be downloaded.
    Failed {
        failures: Vec<(String, String)>,
        folder: PathBuf,
        count: usize,
    },
}

/// What has to happen after the window was shown
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// The game is opened again with the files in this folder.
    Open(PathBuf),
}

/// The bundles which are missing, as numbers of lists and of bundles in them
fn missing(remote: &Remote) -> Vec<(usize, usize)> {
    let lists = remote.lists.iter().enumerate();
    let bundles = lists.flat_map(|(list, content)| content.bundles.iter().enumerate().map(move |(index, bundle)| ((list, index), bundle)));
    bundles.filter(|(_, bundle)| !remote.is_here(bundle)).map(|(place, _)| place).collect()
}

/// How many bundles a game would load from its server
pub fn count_missing(remote: &Remote) -> usize {
    missing(remote).len()
}

/// The folder for the downloaded files of a game
fn target(preferences: &Preferences, name: &str) -> PathBuf {
    preferences.downloads().join(safe_path(name)).join("remote")
}

impl RemoteWindow {
    pub fn new(remote: Remote, servers: Vec<String>, name: &str, paths: Vec<PathBuf>, preferences: &Preferences) -> Self {
        // A game from this folder keeps its files together.
        let downloads = preferences.downloads();
        let own = paths.first().and_then(|path| path.strip_prefix(&downloads).ok()?.iter().next()).map(|part| part.to_string_lossy());
        let is_archive =
            |extension: &str| matches!(extension.to_lowercase().as_str(), "apk" | "xapk" | "apks" | "apkm" | "obb" | "ipa" | "zip");
        let plain = name.rsplit_once('.').filter(|(_, extension)| is_archive(extension)).map_or(name, |(name, _)| name);
        let name = own.map_or_else(|| plain.to_owned(), |own| own.into_owned());
        Self {
            values: remote.values.clone(),
            remote,
            servers,
            excluded: HashSet::new(),
            filter: String::new(),
            address: String::new(),
            name,
            paths,
            news: None,
            state: State::Choosing,
        }
    }

    #[cfg(feature = "screenshots")]
    pub fn is_waiting(&self) -> bool {
        matches!(self.state, State::Looking(..) | State::Loading { .. })
    }

    /// The paths for opening the game together with the downloaded files
    pub fn paths_with(&self, folder: PathBuf) -> Vec<PathBuf> {
        let mut paths = self.paths.clone();
        if !paths.iter().any(|path| folder.starts_with(path)) {
            paths.push(folder);
        }
        paths
    }

    fn receive(&mut self, words: Words) -> Outcome {
        match &self.state {
            State::Looking(index, receiver) => {
                let Ok(result) = receiver.try_recv() else { return Outcome::Stay };
                let index = *index;
                self.news = Some(result.map(|list| {
                    let (count, after) = (number(list.bundles.len()), self.remote.missing(&list).count());
                    let text = match (index.map(|index| self.remote.missing(&self.remote.lists[index]).count()), words) {
                        (Some(before), Words::Vietnamese) => {
                            format!("Danh sách mới nhất thiếu {} bundle (trước đó {}).", number(after), number(before))
                        }
                        (Some(before), _) => {
                            format!("In the newest list, {} bundles are missing (before: {}).", number(after), number(before))
                        }
                        (None, Words::Vietnamese) => format!("Danh sách này có {count} bundle, thiếu {}.", number(after)),
                        (None, _) => format!("This list has {count} bundles, of which {} are missing.", number(after)),
                    };
                    match index {
                        Some(index) => self.remote.lists[index] = list,
                        None => self.remote.lists.insert(0, list),
                    }
                    text
                }));
                self.state = State::Choosing;
            }
            State::Loading { transfer, receiver, folder, count, .. } => {
                let Ok(failures) = receiver.try_recv() else { return Outcome::Stay };
                let is_empty = transfer.files.load(Ordering::Relaxed) == 0;
                let folder = folder.clone();
                if transfer.is_cancelled() {
                    self.state = State::Choosing;
                } else if failures.is_empty() && !is_empty {
                    self.state = State::Choosing;
                    return Outcome::Open(folder);
                } else {
                    self.state = State::Failed { failures, folder, count: *count };
                }
            }
            State::Choosing | State::Failed { .. } => {}
        }
        Outcome::Stay
    }

    pub fn show(&mut self, ctx: &egui::Context, preferences: &mut Preferences, palette: &Palette) -> Outcome {
        let words = preferences.words;
        let mut outcome = self.receive(words);
        let response = Modal::new(Id::unique("remote")).frame(egui::Frame::popup(&ctx.global_style()).inner_margin(20)).show(ctx, |ui| {
            ui.set_width(680.0_f32.min(ctx.content_rect().width() - 60.0));
            ui.label(RichText::new(words.pick("Bundles on the server", "Bundle trên server")).size(18.0).strong());
            ui.add_space(4.0);
            match &self.state {
                State::Choosing | State::Looking(..) => {
                    if self.show_choices(ui, preferences, palette) {
                        outcome = Outcome::Close;
                    }
                }
                State::Loading { transfer, count, size: total, .. } => {
                    let (loaded, files) = (transfer.loaded.load(Ordering::Relaxed), transfer.files.load(Ordering::Relaxed));
                    ui.add_space(10.0);
                    let of = words.pick("of", "trên");
                    let unit = words.pick("files", "file");
                    ui.weak(format!("{} {of} {} {unit} · {}", number(files), number(*count), size(loaded as usize)));
                    // The size is not always known, but the count is.
                    let part = if *total > 0 { loaded as f32 / *total as f32 } else { files as f32 / (*count).max(1) as f32 };
                    ui.add(egui::ProgressBar::new(part.min(1.0)).show_percentage());
                    ui.add_space(10.0);
                    let is_cancelled = transfer.is_cancelled();
                    if ui.add_enabled(!is_cancelled, egui::Button::new(words.pick("Cancel", "Hủy"))).clicked() {
                        transfer.cancel();
                    }
                    ui.ctx().request_repaint_after_secs(0.05);
                }
                State::Failed { .. } => {
                    if let Some(result) = self.show_failures(ui, words, palette) {
                        outcome = result;
                    }
                }
            }
        });
        if matches!(self.state, State::Looking(..) | State::Loading { .. }) {
            return outcome;
        }
        if outcome == Outcome::Stay && response.should_close() { Outcome::Close } else { outcome }
    }

    fn show_failures(&mut self, ui: &mut Ui, words: Words, palette: &Palette) -> Option<Outcome> {
        let State::Failed { failures, folder, count } = &self.state else { return None };
        let text = match words {
            Words::Vietnamese => format!("{} trên {} file không tải được:", number(failures.len()), number(*count)),
            _ => format!("{} of {} files could not be downloaded:", number(failures.len()), number(*count)),
        };
        ui.colored_label(palette.error, text);
        ScrollArea::vertical().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
            for (name, reason) in failures.iter().take(500) {
                ui.weak(format!("{name}: {reason}"));
            }
        });
        ui.add_space(10.0);
        let (mut outcome, mut is_back) = (None, false);
        ui.horizontal(|ui| {
            let button = egui::Button::new(words.pick("Open the game with the others", "Mở game cùng các file còn lại"));
            if ui.add_enabled(folder.is_dir() && failures.len() < *count, button).clicked() {
                outcome = Some(Outcome::Open(folder.clone()));
            }
            is_back = ui.button(words.pick("Back", "Quay lại")).clicked();
            if ui.button(words.pick("Close", "Đóng")).clicked() {
                outcome = Some(Outcome::Close);
            }
        });
        if is_back {
            self.state = State::Choosing;
        }
        outcome
    }

    /// Returns whether the window should be closed.
    fn show_choices(&mut self, ui: &mut Ui, preferences: &mut Preferences, palette: &Palette) -> bool {
        let words = preferences.words;
        let is_looking = matches!(self.state, State::Looking(..));
        let missing = missing(&self.remote);
        ui.weak(match (self.remote.lists.is_empty(), missing.is_empty()) {
            (true, _) => words.pick(
                "This game has no list of bundles on a server. If you know the address of a list, enter it below.",
                "Game này không có danh sách bundle trên server. Nếu biết địa chỉ của danh sách, hãy nhập bên dưới.",
            ),
            (_, true) => {
                words.pick("All bundles in the lists of the game are already open.", "Mọi bundle trong danh sách của game đều đã mở.")
            }
            _ => words.pick(
                "The game loads these bundles from its server. They are not in the files which you have opened.",
                "Game tải các bundle này từ server. Chúng không có trong các file bạn đã mở.",
            ),
        });
        ui.add_space(8.0);
        self.show_lists(ui, words, palette, is_looking);
        self.show_values(ui, words);

        let filter = self.filter.to_lowercase();
        let bundle = |&(list, index): &(usize, usize)| &self.remote.lists[list].bundles[index];
        let shown: Vec<(usize, usize)> =
            missing.iter().copied().filter(|p| filter.is_empty() || bundle(p).name.to_lowercase().contains(&filter)).collect();
        if !missing.is_empty() {
            ui.add_space(6.0);
            let mut all = None;
            ui.horizontal(|ui| {
                let hint = words.pick("Filter by name", "Lọc theo tên");
                ui.add(TextEdit::singleline(&mut self.filter).hint_text(hint).desired_width(240.0));
                if ui.button(words.pick("Select all", "Chọn tất cả")).clicked() {
                    all = Some(true);
                }
                if ui.button(words.pick("Select none", "Bỏ chọn")).clicked() {
                    all = Some(false);
                }
            });
            let addresses = |places: &[(usize, usize)]| {
                places.iter().map(|&(l, i)| self.remote.lists[l].bundles[i].address.clone()).collect::<Vec<_>>()
            };
            // Both buttons only change the rows which are shown.
            match all {
                Some(true) => {
                    let shown: HashSet<String> = addresses(&shown).into_iter().collect();
                    self.excluded.retain(|address| !shown.contains(address));
                }
                Some(false) => self.excluded.extend(addresses(&shown)),
                None => {}
            }
            ui.add_space(4.0);
            egui::Frame::NONE.fill(palette.background).corner_radius(4).inner_margin(6).show(ui, |ui| {
                let height = ui.spacing().interact_size.y;
                ScrollArea::vertical().max_height(230.0).auto_shrink([false, true]).show_rows(ui, height, shown.len(), |ui, range| {
                    for &(list, index) in &shown[range] {
                        self.show_bundle(ui, list, index);
                    }
                });
            });
        }
        self.show_address(ui, words, is_looking);
        self.show_news(ui, palette);
        let is_wanted = |p: &(usize, usize)| !self.excluded.contains(&self.remote.lists[p.0].bundles[p.1].address);
        let wanted_count = missing.iter().filter(|p| is_wanted(p)).count();
        let wanted_size: u64 = missing.iter().filter(|p| is_wanted(p)).filter_map(|p| self.remote.lists[p.0].bundles[p.1].size).sum();
        ui.add_space(8.0);
        let folder = target(preferences, &self.name);
        show_folder(ui, preferences, &folder);
        ui.checkbox(
            &mut preferences.shows_remote,
            words.pick("Show this window after opening a game with such bundles", "Hiện cửa sổ này sau khi mở game có bundle như vậy"),
        );
        ui.add_space(10.0);
        let mut is_closed = false;
        ui.horizontal(|ui| {
            let unit = if wanted_count == 1 { "bundle" } else { words.pick("bundles", "bundle") };
            let mut text = format!("{} {} {unit}", words.pick("Download and open", "Tải và mở"), number(wanted_count));
            if wanted_size > 0 {
                text += &format!(" ({})", size(wanted_size as usize));
            }
            let button = egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(palette.accent);
            // Addresses are only complete if all values are known.
            let files = || self.wanted(&missing, &folder);
            let is_ready = wanted_count > 0 && !is_looking && files().len() == wanted_count;
            let response = ui.add_enabled(is_ready, button);
            let response = response.on_disabled_hover_text(words.pick(
                "Select bundles, and enter the address of the server if it is missing.",
                "Hãy chọn bundle, và nhập địa chỉ server nếu còn thiếu.",
            ));
            if response.clicked() {
                let files = files();
                self.start(ui.ctx(), files, folder.clone(), wanted_size);
            }
            is_closed = ui.button(words.pick("Close", "Đóng")).clicked();
            if is_looking {
                ui.spinner();
            }
        });
        is_closed
    }

    fn wanted(&self, places: &[(usize, usize)], folder: &Path) -> Vec<Wanted> {
        let bundles = places.iter().map(|&(list, index)| &self.remote.lists[list].bundles[index]);
        let bundles = bundles.filter(|bundle| !self.excluded.contains(&bundle.address));
        bundles.filter_map(|bundle| Wanted::new(bundle, &self.values, folder)).collect()
    }

    /// Shows where the lists come from, and lets the user look for newer ones.
    fn show_lists(&mut self, ui: &mut Ui, words: Words, palette: &Palette, is_looking: bool) {
        let mut chosen = None;
        for (index, list) in self.remote.lists.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(list.kind.name()).strong().color(palette.strong));
                let missing = self.remote.missing(list).count();
                let text = match words {
                    Words::Vietnamese => format!("thiếu {} / {}", number(missing), number(list.bundles.len())),
                    _ => format!("{} of {} missing", number(missing), number(list.bundles.len())),
                };
                ui.label(text);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if list.can_be_newer() {
                        let button = egui::Button::new(words.pick("Look for a newer list", "Tìm danh sách mới hơn"));
                        let hint = words.pick("Asks the server of the game.", "Hỏi server của game.");
                        if ui.add_enabled(!is_looking, button).on_hover_text(hint).clicked() {
                            chosen = Some(index);
                        }
                    }
                    ui.add(egui::Label::new(RichText::new(&list.origin).weak().size(12.0)).truncate()).on_hover_text(&list.origin);
                });
            });
        }
        if let Some(index) = chosen {
            let (list, values) = (self.remote.lists[index].clone(), self.values.clone());
            // The server would only answer that there is no such file.
            if let Some(name) = list.needed_for_newer(&values).first() {
                let name = if name == SERVER { words.pick("Address of the server", "Địa chỉ server") } else { name.as_str() };
                self.news = Some(Err(match words {
                    Words::Vietnamese => format!("Hãy nhập “{name}” ở trên trước."),
                    _ => format!("Enter “{name}” above first."),
                }));
                return;
            }
            self.look(ui.ctx(), Some(index), move || list.newest(&values, &|address| fetch_list(address)));
        }
    }

    /// The fields for the parts of addresses which are only known when the game runs
    fn show_values(&mut self, ui: &mut Ui, words: Words) {
        let mut names: Vec<String> = Vec::new();
        for name in self.remote.lists.iter().flat_map(RemoteList::variables) {
            if !names.contains(&name) && !self.remote.values.contains_key(&name) {
                names.push(name);
            }
        }
        for name in names {
            let is_server = name == SERVER;
            ui.horizontal(|ui| {
                let label = ui.label(if is_server { words.pick("Address of the server", "Địa chỉ server") } else { name.as_str() });
                let hint =
                    if is_server { "https://cdn.example.com/bundles/Android" } else { words.pick("for example prod", "ví dụ prod") };
                let value = self.values.entry(name.clone()).or_default();
                ui.add(TextEdit::singleline(value).hint_text(hint).desired_width(ui.available_width() - 110.0)).labelled_by(label.id);
                if !self.servers.is_empty() {
                    ui.menu_button(words.pick("In the code", "Có trong code"), |ui| {
                        for server in &self.servers {
                            if ui.add(egui::Button::new(server).truncate()).clicked() {
                                value.clone_from(server);
                                ui.close();
                            }
                        }
                    });
                }
            });
            if !is_server {
                let text = words
                    .pick("The game calculates this part of the address when it runs.", "Game chỉ tính phần này của địa chỉ khi chạy.");
                ui.weak(RichText::new(text).size(12.0));
            }
        }
    }

    fn show_bundle(&mut self, ui: &mut Ui, list: usize, index: usize) {
        let bundle = &self.remote.lists[list].bundles[index];
        ui.horizontal(|ui| {
            let mut is_wanted = !self.excluded.contains(&bundle.address);
            let checkbox = ui.checkbox(&mut is_wanted, "");
            if checkbox.changed() {
                if is_wanted {
                    self.excluded.remove(&bundle.address);
                } else {
                    self.excluded.insert(bundle.address.clone());
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.weak(bundle.size.map(|bytes| size(bytes as usize)).unwrap_or_default());
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let label = ui.add(egui::Label::new(&bundle.name).truncate()).on_hover_text(&bundle.address);
                    checkbox.labelled_by(label.id);
                });
            });
        });
    }

    /// The field for a list which the game does not have
    fn show_address(&mut self, ui: &mut Ui, words: Words, is_looking: bool) {
        ui.add_space(6.0);
        let id = Id::unique("another list");
        egui::CollapsingHeader::new(words.pick("Another list", "Danh sách khác"))
            .id_salt(id)
            .default_open(self.remote.lists.is_empty())
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let hint = "https://…/catalog_1.0.hash, …/Package.version";
                    ui.add(TextEdit::singleline(&mut self.address).hint_text(hint).desired_width(ui.available_width() - 80.0));
                    let button = egui::Button::new(words.pick("Look", "Tìm"));
                    if ui.add_enabled(!is_looking && !self.address.trim().is_empty(), button).clicked() {
                        let address = self.address.clone();
                        self.look(ui.ctx(), None, move || remote::download(&address, &|address| fetch_list(address)));
                    }
                });
                ui.weak(
                RichText::new(words.pick(
                    "A catalog of Addressables (.hash, .json, .bin), a list of YooAsset (.version, .bytes), or a folder with asset bundles",
                    "Catalog của Addressables (.hash, .json, .bin), danh sách của YooAsset (.version, .bytes), hoặc thư mục asset bundle",
                ))
                .size(12.0),
            );
            });
    }

    fn show_news(&self, ui: &mut Ui, palette: &Palette) {
        match &self.news {
            Some(Ok(text)) => drop(ui.label(text)),
            Some(Err(text)) => drop(ui.colored_label(palette.error, text)),
            None => {}
        }
    }

    /// Looks for a list in another thread.
    fn look(
        &mut self,
        ctx: &egui::Context,
        index: Option<usize>,
        look: impl FnOnce() -> ripper_core::io::Result<RemoteList> + Send + 'static,
    ) {
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(look().map_err(|error| error.to_string()));
            ctx.request_repaint();
        });
        (self.state, self.news) = (State::Looking(index, receiver), None);
    }

    fn start(&mut self, ctx: &egui::Context, files: Vec<Wanted>, folder: PathBuf, size: u64) {
        let (sender, receiver) = channel();
        let (transfer, count, ctx) = (Arc::new(Transfer::default()), files.len(), ctx.clone());
        let thread_transfer = transfer.clone();
        std::thread::spawn(move || {
            let _ = sender.send(fetch_files(&files, &thread_transfer));
            ctx.request_repaint();
        });
        (self.state, self.news) = (State::Loading { transfer, receiver, folder, count, size }, None);
    }
}

/// Shows where files are downloaded to, and lets the user choose another place.
pub fn show_folder(ui: &mut Ui, preferences: &mut Preferences, folder: &PathBuf) {
    let words = preferences.words;
    ui.horizontal(|ui| {
        if ui.button(words.pick("Choose folder…", "Chọn thư mục…")).clicked()
            && let Some(chosen) = choose_folder(Some(&preferences.downloads()))
        {
            preferences.download_folder = Some(chosen);
        }
        if folder.is_dir() && ui.button(words.pick("Open", "Mở")).clicked() {
            open_folder(folder);
        }
        ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
        let text = folder.display().to_string();
        ui.add(egui::Label::new(&text).truncate()).on_hover_text(text);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::serve;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    struct Shown {
        window: RemoteWindow,
        preferences: Preferences,
        outcome: Outcome,
    }

    fn wait(harness: &mut Harness<Shown>, is_done: impl Fn(&Harness<Shown>) -> bool) {
        for _ in 0..500 {
            harness.step();
            if is_done(harness) {
                // The window moves to the center again after its size has changed.
                harness.run_steps(4);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let window = &harness.state().window;
        panic!("nothing has happened: {:?}, {} lists", window.news, window.remote.lists.len());
    }

    fn show(ui: &mut Ui, state: &mut Shown) {
        let outcome = state.window.show(ui.ctx(), &mut state.preferences, &crate::theme::DARK);
        if outcome != Outcome::Stay {
            state.outcome = outcome;
        }
    }

    /// A catalog with the bundles `a.bundle` and `b.bundle`
    const CATALOG: &[u8] = br#"{"m_InternalIds": ["{Game.Server}/a.bundle", "{Game.Server}/b.bundle"],
        "m_ProviderIds": ["AssetBundleProvider"],
        "m_EntryDataString": "AgAAAAAAAAAAAAAA/////wAAAAD/////AAAAAAAAAAABAAAAAAAAAP////8AAAAA/////wAAAAAAAAAA"}"#;

    #[test]
    fn newer_lists_need_all_parts_of_the_address() {
        let server = serve(vec![("/prod/catalog_1.json", CATALOG.to_vec())]);
        let newer = vec![format!("{server}/{{Game.Channel}}/catalog_1.json")];
        let list = RemoteList { kind: remote::Kind::Addressables, origin: "catalog.json".into(), newer, bundles: Vec::new() };
        let preferences = Preferences::default();
        let mut remote = Remote::default();
        remote.lists.push(list);
        let window = RemoteWindow::new(remote, Vec::new(), "My game.apk", vec!["My game.apk".into()], &preferences);
        let state = Shown { window, preferences, outcome: Outcome::Stay };
        let mut harness = Harness::builder().with_size(vec2(1000.0, 900.0)).allow_missing_glyphs().build_ui_state(show, state);
        harness.run_steps(4);
        harness.get_by_label("Look for a newer list").click();
        harness.run_steps(4);
        assert!(harness.query_by_label_contains("Enter “Game.Channel” above first").is_some());

        harness.state_mut().window.values.insert("Game.Channel".to_owned(), "prod".to_owned());
        harness.get_by_label("Look for a newer list").click();
        wait(&mut harness, |h| h.query_by_label_contains("2 of 2 missing").is_some());
        assert!(harness.query_by_label_contains("above first").is_none());
    }

    #[test]
    fn bundles_from_a_list_are_downloaded() {
        let downloads = std::env::temp_dir().join(format!("rustripper-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&downloads);
        // The catalog has two bundles, and only the first one is on the server.
        let server = serve(vec![("/catalog_1.json", CATALOG.to_vec()), ("/files/a.bundle", b"UnityFS".to_vec())]);
        let preferences = Preferences { download_folder: Some(downloads.clone()), ..Default::default() };
        let mut window = RemoteWindow::new(Remote::default(), Vec::new(), "My game.apk", vec!["My game.apk".into()], &preferences);
        window.address = format!("{server}/catalog_1.json");
        window.values.insert("Game.Server".to_owned(), format!("{server}/files/"));
        let state = Shown { window, preferences, outcome: Outcome::Stay };
        let mut harness = Harness::builder().with_size(vec2(1000.0, 900.0)).allow_missing_glyphs().build_ui_state(show, state);
        harness.run();
        assert!(harness.query_by_label_contains("no list of bundles").is_some());
        harness.get_by_role_and_label(Role::Button, "Look").click();
        wait(&mut harness, |h| h.query_by_label("Download and open 2 bundles").is_some());

        // One of the files is missing, so the game is not opened at once.
        harness.get_by_label("Download and open 2 bundles").click();
        wait(&mut harness, |h| h.query_by_label_contains("1 of 2 files could not").is_some());
        assert_eq!(harness.state().outcome, Outcome::Stay);
        harness.get_by_label("Back").click();
        harness.run_steps(4);
        harness.state_mut().window.filter = "b.b".to_owned();
        harness.run_steps(4);
        harness.get_by_label("Select none").click();
        wait(&mut harness, |h| h.query_by_label("Download and open 1 bundle").is_some());
        harness.get_by_label("Download and open 1 bundle").click();
        wait(&mut harness, |h| h.state().outcome != Outcome::Stay);
        let folder = downloads.join("My game").join("remote");
        assert_eq!(harness.state().outcome, Outcome::Open(folder.clone()));
        assert_eq!(std::fs::read(folder.join("a.bundle")).unwrap(), b"UnityFS");
        assert_eq!(harness.state().window.paths_with(folder.clone()), [PathBuf::from("My game.apk"), folder.clone()]);
        std::fs::remove_dir_all(&downloads).unwrap();

        // A game which was copied from a device already has its own folder, which is opened as a whole.
        let preferences = Preferences { download_folder: Some(downloads.clone()), ..Default::default() };
        let game = downloads.join("com.example-3");
        let window = RemoteWindow::new(Remote::default(), Vec::new(), "com.example-3", vec![game.clone()], &preferences);
        let folder = target(&preferences, &window.name);
        assert_eq!((folder.clone(), window.paths_with(folder)), (game.join("remote"), vec![game]));
    }
}
