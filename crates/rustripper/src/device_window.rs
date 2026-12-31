//! Lists the games on connected Android devices, and copies the APK files of one of them to open it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Align, Color32, Id, Layout, Modal, RichText, ScrollArea, Sense, TextEdit, Ui, vec2};

use crate::adb::{Device, Package, Server, folder_name};
use crate::download::Transfer;
use crate::language::{Words, number, size};
use crate::preferences::Preferences;
use crate::remote_window::show_folder;
use crate::theme::Palette;

pub struct DeviceWindow {
    server: Server,
    devices: Vec<Device>,
    /// The serial number of the device whose games are shown
    chosen: Option<String>,
    packages: Vec<Package>,
    /// The name of the selected app
    selected: Option<String>,
    filter: String,
    shows_all: bool,
    /// The address of an emulator or a device in the network
    address: String,
    problem: Option<String>,
    work: Work,
    /// Tells threads that nobody waits for them any more.
    transfer: Arc<Transfer>,
    receiver: Receiver<Message>,
}

#[derive(Clone, PartialEq, Eq)]
enum Work {
    Nothing,
    /// Looks for devices or for games.
    Looking,
    /// Copies files with this size in total. It is not known at the start.
    Copying(Arc<Size>),
}

#[derive(Default)]
struct Size(AtomicU64);

impl PartialEq for Size {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Size {}

enum Message {
    /// The devices, and which of them should be used
    Devices(Vec<Device>, Option<String>),
    Package(Package),
    /// All packages were found.
    Finished,
    Copied(PathBuf),
    Failed(String),
}

/// What has to happen after the window was shown
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// The files of a game are in this folder.
    Open(PathBuf),
}

impl DeviceWindow {
    pub fn new(ctx: &egui::Context) -> Self {
        Self::with_server(ctx, Server::new())
    }

    fn with_server(ctx: &egui::Context, server: Server) -> Self {
        let mut window = Self {
            server,
            devices: Vec::new(),
            chosen: None,
            packages: Vec::new(),
            selected: None,
            filter: String::new(),
            shows_all: false,
            address: String::new(),
            problem: None,
            work: Work::Nothing,
            transfer: Arc::default(),
            receiver: channel().1,
        };
        window.look_for_devices(ctx, None);
        window
    }

    #[cfg(feature = "screenshots")]
    pub fn is_waiting(&self) -> bool {
        self.work != Work::Nothing
    }

    /// Runs something in another thread. What was running before is stopped.
    fn start(
        &mut self,
        ctx: &egui::Context,
        work: Work,
        run: impl FnOnce(&Transfer, &dyn Fn(Message)) -> Result<(), String> + Send + 'static,
    ) {
        self.transfer.cancel();
        let (sender, receiver): (Sender<Message>, _) = channel();
        let transfer = Arc::new(Transfer::default());
        (self.transfer, self.receiver, self.work, self.problem) = (transfer.clone(), receiver, work, None);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            // Nobody listens any more after the window was closed.
            let send = |message| {
                let _ = sender.send(message);
                ctx.request_repaint();
            };
            if let Err(error) = run(&transfer, &send) {
                send(Message::Failed(error));
            }
        });
    }

    /// Looks for devices, and connects to one in the network before if there is an address.
    fn look_for_devices(&mut self, ctx: &egui::Context, address: Option<String>) {
        let server = self.server;
        self.start(ctx, Work::Looking, move |_, send| {
            let connected = address.map(|address| server.connect(&address)).transpose()?;
            send(Message::Devices(server.devices()?, connected));
            Ok(())
        });
    }

    fn look_for_games(&mut self, ctx: &egui::Context, serial: String) {
        self.packages.clear();
        (self.chosen, self.selected) = (Some(serial.clone()), None);
        let server = self.server;
        self.start(ctx, Work::Looking, move |transfer, send| {
            server.packages(&serial, |package| {
                send(Message::Package(package));
                !transfer.is_cancelled()
            })?;
            send(Message::Finished);
            Ok(())
        });
    }

    fn copy(&mut self, ctx: &egui::Context, serial: String, package: Package, folder: PathBuf) {
        let (server, size) = (self.server, Arc::new(Size::default()));
        self.start(ctx, Work::Copying(size.clone()), move |transfer, send| {
            let files = server.apk_files(&serial, &package)?;
            size.0.store(files.iter().map(|(_, size)| size).sum(), Ordering::Relaxed);
            server.pull(&serial, &files, &folder, transfer)?;
            send(Message::Copied(folder));
            Ok(())
        });
    }

    fn receive(&mut self, ctx: &egui::Context) -> Outcome {
        while let Ok(message) = self.receiver.try_recv() {
            match message {
                Message::Devices(devices, wanted) => {
                    self.devices = devices;
                    self.work = Work::Nothing;
                    let mut ready = self.devices.iter().filter(|device| device.is_ready()).map(|device| &device.serial);
                    let next =
                        [wanted, self.chosen.clone()].into_iter().flatten().find(|serial| ready.clone().any(|other| other == serial));
                    match next.or_else(|| ready.next().cloned()) {
                        Some(serial) => self.look_for_games(ctx, serial),
                        None => {
                            self.packages.clear();
                            (self.chosen, self.selected) = (None, None);
                        }
                    }
                    return Outcome::Stay;
                }
                Message::Package(package) => {
                    let place = self.packages.partition_point(|other| other.name < package.name);
                    self.packages.insert(place, package);
                }
                Message::Finished => self.work = Work::Nothing,
                Message::Copied(folder) => return Outcome::Open(folder),
                Message::Failed(error) => {
                    self.work = Work::Nothing;
                    self.problem = Some(error);
                }
            }
        }
        Outcome::Stay
    }

    pub fn show(&mut self, ctx: &egui::Context, preferences: &mut Preferences, palette: &Palette) -> Outcome {
        let words = preferences.words;
        let mut outcome = self.receive(ctx);
        let response = Modal::new(Id::unique("device")).frame(egui::Frame::popup(&ctx.global_style()).inner_margin(20)).show(ctx, |ui| {
            ui.set_width(600.0_f32.min(ctx.content_rect().width() - 60.0));
            ui.label(RichText::new(words.pick("Get a game from an Android device", "Lấy game từ máy Android")).size(18.0).strong());
            ui.add_space(4.0);
            if let Work::Copying(total) = &self.work {
                let (loaded, total) = (self.transfer.loaded.load(Ordering::Relaxed), total.0.load(Ordering::Relaxed));
                ui.add_space(10.0);
                ui.weak(format!(
                    "{} {}",
                    words.pick("Copying the APK of", "Đang kéo APK của"),
                    self.selected.as_deref().unwrap_or_default()
                ));
                let bar = egui::ProgressBar::new(if total > 0 { (loaded as f64 / total as f64).min(1.0) as f32 } else { 0.0 });
                ui.add(bar.text(format!("{} / {}", size(loaded as usize), size(total as usize))));
                ui.add_space(10.0);
                if ui.button(words.pick("Cancel", "Hủy")).clicked() {
                    self.transfer.cancel();
                    self.work = Work::Nothing;
                    self.receiver = channel().1;
                }
                ui.ctx().request_repaint_after_secs(0.05);
                return;
            }
            self.show_devices(ui, words);
            ui.add_space(8.0);
            self.show_games(ui, words, palette);
            if let Some(problem) = &self.problem {
                ui.add_space(6.0);
                ui.colored_label(palette.error, problem);
                if problem.contains("was not found") {
                    ui.hyperlink_to(
                        words.pick("Download adb from Google", "Tải adb từ Google"),
                        "https://developer.android.com/tools/releases/platform-tools",
                    );
                }
            }
            ui.add_space(8.0);
            let package = self.packages.iter().find(|package| Some(&package.name) == self.selected.as_ref()).cloned();
            let folder = preferences.downloads().join(package.as_ref().map(folder_name).unwrap_or_default());
            show_folder(ui, preferences, &folder);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let text = RichText::new(words.pick("Copy the APK and open it", "Kéo APK và mở")).color(Color32::WHITE);
                let button = egui::Button::new(text).fill(palette.accent);
                if ui.add_enabled(package.is_some(), button).clicked()
                    && let (Some(serial), Some(package)) = (self.chosen.clone(), package)
                {
                    self.copy(ui.ctx(), serial, package, folder);
                }
                if ui.button(words.pick("Close", "Đóng")).clicked() {
                    outcome = Outcome::Close;
                }
            });
        });
        let is_copying = matches!(self.work, Work::Copying(_));
        if outcome == Outcome::Stay && !is_copying && response.should_close() {
            outcome = Outcome::Close;
        }
        if outcome != Outcome::Stay {
            self.transfer.cancel();
        }
        outcome
    }

    fn show_devices(&mut self, ui: &mut Ui, words: Words) {
        let mut wanted = None;
        ui.horizontal_wrapped(|ui| {
            for device in &self.devices {
                let is_chosen = self.chosen.as_ref() == Some(&device.serial);
                // An emulator can be there twice, with its name and with its address.
                let is_unique = self.devices.iter().filter(|other| other.name == device.name).count() == 1;
                let name = if is_unique { device.name.clone() } else { format!("{} ({})", device.name, device.serial) };
                let button = egui::Button::selectable(is_chosen, name);
                let hint = match device.state.as_str() {
                    "unauthorized" => {
                        words.pick("Allow USB debugging on the device, then refresh.", "Hãy cho phép gỡ lỗi USB trên máy rồi làm mới.")
                    }
                    "device" => &device.serial,
                    state => state,
                };
                let response = ui.add_enabled(device.is_ready(), button);
                if response.on_hover_text(hint).on_disabled_hover_text(hint).clicked() {
                    wanted = Some(device.serial.clone());
                }
            }
            if self.devices.is_empty() && self.work == Work::Nothing {
                ui.weak(words.pick("No device is connected.", "Chưa có máy nào được kết nối."));
            }
            if ui.button(words.pick("Refresh", "Làm mới")).clicked() {
                self.look_for_devices(ui.ctx(), None);
            }
            if self.work == Work::Looking {
                ui.spinner();
            }
        });
        if let Some(serial) = wanted {
            self.look_for_games(ui.ctx(), serial);
        }
        ui.horizontal(|ui| {
            let label = ui.label(words.pick("Emulator or network", "Máy ảo hoặc mạng"));
            let field =
                ui.add(TextEdit::singleline(&mut self.address).hint_text("127.0.0.1:5555").desired_width(180.0)).labelled_by(label.id);
            let is_entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button(words.pick("Connect", "Kết nối")).clicked() || is_entered {
                // The example in the field is the address of most emulators.
                let address = if self.address.trim().is_empty() { "127.0.0.1:5555" } else { self.address.trim() };
                self.look_for_devices(ui.ctx(), Some(address.to_owned()));
            }
        });
    }

    fn show_games(&mut self, ui: &mut Ui, words: Words, palette: &Palette) {
        let filter = self.filter.to_lowercase();
        let is_shown = |package: &&Package| (self.shows_all || package.is_unity) && package.name.to_lowercase().contains(&filter);
        let shown: Vec<&Package> = self.packages.iter().filter(is_shown).collect();
        ui.horizontal(|ui| {
            let hint = words.pick("Filter by name", "Lọc theo tên");
            ui.add(TextEdit::singleline(&mut self.filter).hint_text(hint).desired_width(240.0));
            ui.checkbox(&mut self.shows_all, words.pick("Also other apps", "Cả app khác"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.weak(format!(
                    "{} {}",
                    number(shown.len()),
                    if self.shows_all { words.pick("apps", "app") } else { words.pick("Unity games", "game Unity") }
                ));
            });
        });
        ui.add_space(4.0);
        egui::Frame::NONE.fill(palette.background).corner_radius(4).inner_margin(4).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            const HEIGHT: f32 = 26.0;
            ScrollArea::vertical().min_scrolled_height(260.0).max_height(260.0).auto_shrink(false).show_rows(
                ui,
                HEIGHT,
                shown.len(),
                |ui, range| {
                    for package in &shown[range] {
                        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::click());
                        let is_selected = Some(&package.name) == self.selected.as_ref();
                        if is_selected || response.hovered() {
                            ui.painter().rect_filled(rect, 4.0, if is_selected { palette.selection } else { palette.hover });
                        }
                        let font = |size| egui::FontId::proportional(size);
                        let painter = ui.painter_at(rect);
                        painter.text(
                            rect.left_center() + vec2(8.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            &package.name,
                            font(13.5),
                            palette.text,
                        );
                        if let Some(version) = package.version {
                            let place = rect.right_center() - vec2(10.0, 0.0);
                            painter.text(place, egui::Align2::RIGHT_CENTER, version, font(12.0), palette.muted);
                        }
                        if response.clicked() {
                            self.selected = Some(package.name.clone());
                        }
                    }
                },
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::tests::serve;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    struct Shown {
        window: Option<DeviceWindow>,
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
        panic!("nothing has happened");
    }

    #[test]
    fn the_game_of_a_device_is_copied() {
        let downloads = std::env::temp_dir().join(format!("rustripper-device-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&downloads);
        let apps =
            "0 package:/data/app/y/base.apk=org.notes versionCode:1\n1 package:/data/app/x/base.apk=com.example.game versionCode:12\n";
        let server = serve(apps, b"PK12345");
        let show = move |ui: &mut Ui, state: &mut Shown| {
            let window = state.window.get_or_insert_with(|| DeviceWindow::with_server(ui.ctx(), server));
            let outcome = window.show(ui.ctx(), &mut state.preferences, &crate::theme::DARK);
            if outcome != Outcome::Stay {
                state.outcome = outcome;
            }
        };
        let preferences = Preferences { download_folder: Some(downloads.clone()), ..Default::default() };
        let state = Shown { window: None, preferences, outcome: Outcome::Stay };
        let mut harness = Harness::builder().with_size(vec2(900.0, 800.0)).allow_missing_glyphs().build_ui_state(show, state);
        // The only device is chosen without a click.
        wait(&mut harness, |h| h.query_by_label("1 Unity games").is_some());
        assert!(harness.query_by_label("Phone 1").is_some());
        harness.get_by_label("Also other apps").click();
        wait(&mut harness, |h| h.query_by_label("2 apps").is_some());
        harness.state_mut().window.as_mut().unwrap().selected = Some("com.example.game".to_owned());
        harness.step();
        harness.get_by_label("Copy the APK and open it").click();
        wait(&mut harness, |h| h.state().outcome != Outcome::Stay);
        let folder = downloads.join("com.example.game-12");
        assert_eq!(harness.state().outcome, Outcome::Open(folder.clone()));
        assert_eq!(std::fs::read(folder.join("base.apk")).unwrap(), b"PK12345");
        std::fs::remove_dir_all(downloads).unwrap();
    }
}
