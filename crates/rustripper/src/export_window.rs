//! Lets the user choose what is written into a folder, and shows how far that is.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Id, Modal, RichText, Ui, vec2};
use ripper_code::repair::{Check, export_checked};
use ripper_core::Progress;
use ripper_core::export::Report;
use ripper_core::options::Choice;
use ripper_core::project::{FileKind, Project};

use crate::icons;
use crate::language::{Words, number};
use crate::preferences::Preferences;
use crate::theme::Palette;
use crate::tree::kind_counts;

pub struct ExportWindow {
    /// The path of the exported folder in the project. It is empty for the whole project.
    scope: String,
    files: Vec<usize>,
    counts: Vec<(FileKind, usize)>,
    excluded: HashSet<FileKind>,
    folder: Option<PathBuf>,
    state: State,
    /// Whether the settings should be shown, which is taken by the app
    pub wants_settings: bool,
}

enum State {
    Choosing,
    Running(Progress, Receiver<Result<(Report, Check), String>>),
    Finished(Report, Check),
    Failed(String),
}

impl ExportWindow {
    /// `wanted` are the kinds of files which are selected at first, or nothing for those of the settings.
    pub fn new(project: &Project, scope: String, files: Vec<usize>, wanted: &[FileKind], preferences: &Preferences) -> Self {
        let counts = kind_counts(project, &files);
        // A filter in the tree is a better guess than the settings.
        let excluded = if wanted.is_empty() {
            preferences.excluded.iter().copied().collect()
        } else {
            counts.iter().map(|c| c.0).filter(|kind| !wanted.contains(kind)).collect()
        };
        let folder = preferences.export_folder.clone();
        Self { scope, files, counts, excluded, folder, state: State::Choosing, wants_settings: false }
    }

    /// Shows the end of an export for pictures: without errors, with repaired ones, with errors which are left, without an editor.
    #[cfg(feature = "screenshots")]
    pub fn show_example(&mut self, number: usize) {
        let left = vec!["Assets/Scripts/Game/Player.cs(12,5): error CS0103: The name 'x' does not exist".to_owned(); 3 * (number / 2)];
        let version = "6000.3.16f1".parse().unwrap_or_default();
        let check = match number {
            0 => Check::Done(ripper_code::repair::Outcome { version, found: 0, statements: 0, methods: 0, left }),
            3 => Check::NoEditor,
            _ => Check::Done(ripper_code::repair::Outcome { version, found: 155, statements: 120, methods: 30, left }),
        };
        self.folder = Some(PathBuf::from("Project"));
        self.state = State::Finished(Report { written: 6461, ..Report::default() }, check);
    }

    /// Returns false when the window is closed.
    pub fn show(&mut self, ctx: &egui::Context, project: &Arc<Project>, preferences: &mut Preferences, palette: &Palette) -> bool {
        let words = preferences.words;
        let mut is_open = true;
        let response = Modal::new(Id::unique("export")).frame(egui::Frame::popup(&ctx.global_style()).inner_margin(20)).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.add_space(4.0);
            ui.label(RichText::new(words.pick("Export to a folder", "Xuất ra thư mục")).size(18.0).strong());
            ui.add_space(4.0);
            match &self.state {
                State::Choosing => is_open = self.show_choices(ui, project, preferences, palette),
                State::Running(progress, _) => {
                    let (step, part) = progress.state();
                    ui.add_space(10.0);
                    ui.weak(step_name(&step, words));
                    let bar = egui::ProgressBar::new(part.unwrap_or(0.0));
                    ui.add(if part.is_some() { bar.show_percentage() } else { bar.animate(true) });
                    ui.add_space(10.0);
                    if ui.button(words.pick("Cancel", "Hủy")).clicked() {
                        progress.cancel();
                    }
                    ui.ctx().request_repaint_after_secs(0.05);
                }
                State::Finished(report, check) => {
                    ui.label(format!("{} {}", number(report.written), words.pick("files were written.", "file đã được ghi.")));
                    for (list, text) in [
                        (&report.failed, words.pick("files could not be created:", "file không tạo được:")),
                        (&report.incomplete, words.pick("files are not complete:", "file chưa đầy đủ:")),
                    ] {
                        if list.is_empty() {
                            continue;
                        }
                        ui.colored_label(palette.error, format!("{} {text}", number(list.len())));
                        egui::ScrollArea::vertical().id_salt(text).max_height(120.0).show(ui, |ui| {
                            for (path, reason) in list.iter().take(500) {
                                ui.weak(format!("{path}: {reason}"));
                            }
                        });
                    }
                    show_check(ui, check, words, palette);
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button(words.pick("Open the folder", "Mở thư mục")).clicked()
                            && let Some(folder) = &self.folder
                        {
                            open_folder(folder);
                        }
                        is_open = !ui.button(words.pick("Close", "Đóng")).clicked();
                    });
                }
                State::Failed(error) => {
                    ui.colored_label(palette.error, error);
                    ui.add_space(10.0);
                    is_open = !ui.button(words.pick("Close", "Đóng")).clicked();
                }
            }
        });
        if let State::Running(_, receiver) = &self.state {
            if let Ok(result) = receiver.try_recv() {
                if let (true, true, Some(folder)) = (result.is_ok(), preferences.shows_exported, &self.folder) {
                    open_folder(folder);
                }
                self.state = result.map_or_else(State::Failed, |(report, check)| State::Finished(report, check));
            }
            return true;
        }
        is_open && !response.should_close()
    }

    fn show_choices(&mut self, ui: &mut Ui, project: &Arc<Project>, preferences: &mut Preferences, palette: &Palette) -> bool {
        let words = preferences.words;
        let scope = if self.scope.is_empty() { words.pick("The whole project", "Toàn bộ project") } else { &self.scope };
        ui.weak(scope);
        ui.add_space(8.0);
        egui::Grid::new("kinds").num_columns(2).spacing(vec2(24.0, 4.0)).show(ui, |ui| {
            for (index, &(kind, count)) in self.counts.iter().enumerate() {
                ui.horizontal(|ui| {
                    let mut is_wanted = !self.excluded.contains(&kind);
                    if ui.checkbox(&mut is_wanted, "").changed() {
                        if is_wanted {
                            self.excluded.remove(&kind)
                        } else {
                            self.excluded.insert(kind)
                        };
                    }
                    let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                    icons::file(ui.painter(), rect, kind, palette);
                    ui.label(kind_name(kind, words));
                    ui.weak(number(count));
                });
                if index % 2 == 1 {
                    ui.end_row();
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(words.pick("Choose folder…", "Chọn thư mục…")).clicked()
                && let Some(folder) = choose_folder(self.folder.as_ref())
            {
                self.folder = Some(folder);
            }
            let text = self.folder.as_ref().map(|f| f.display().to_string());
            ui.add(egui::Label::new(text.unwrap_or_else(|| words.pick("No folder chosen", "Chưa chọn thư mục").to_owned())).truncate());
        });
        ui.horizontal(|ui| {
            let options = &preferences.export;
            let mut texts = vec![format!("{} {}", words.pick("Textures:", "Texture:"), options.images.code().to_uppercase())];
            let sounds = if options.audio == Default::default() { words.pick("original", "gốc") } else { "WAV" };
            texts.push(format!("{} {sounds}", words.pick("Sounds:", "Âm thanh:")));
            if !options.has_meta_files {
                texts.push(words.pick("without .meta", "không có .meta").to_owned());
            }
            ui.weak(texts.join(" · "));
            self.wants_settings |= ui.link(words.pick("Change…", "Thay đổi…")).clicked();
        });
        let is_filled = self.folder.as_ref().and_then(|f| std::fs::read_dir(f).ok()).is_some_and(|mut entries| entries.next().is_some());
        if is_filled {
            let text = words.pick(
                "The folder has files. Those with the same names will be replaced.",
                "Thư mục đã có file. Các file trùng tên sẽ bị ghi đè.",
            );
            ui.colored_label(palette.code.type_name, text);
        }
        ui.add_space(12.0);
        let mut is_open = true;
        ui.horizontal(|ui| {
            let count: usize = self.counts.iter().filter(|(kind, _)| !self.excluded.contains(kind)).map(|c| c.1).sum();
            let text = format!("{} {} {}", words.pick("Export", "Xuất"), number(count), words.pick("files", "file"));
            let button = egui::Button::new(RichText::new(text).color(egui::Color32::WHITE)).fill(palette.accent);
            if ui.add_enabled(self.folder.is_some() && count > 0, button).clicked() {
                self.start(ui.ctx(), project, preferences);
            }
            is_open = !ui.button(words.pick("Cancel", "Hủy")).clicked();
        });
        is_open
    }

    fn start(&mut self, ctx: &egui::Context, project: &Arc<Project>, preferences: &mut Preferences) {
        let Some(folder) = self.folder.clone() else { return };
        preferences.export_folder = Some(folder.clone());
        let (options, threads) = (preferences.export.clone(), preferences.threads);
        let files: Vec<usize> = self.files.iter().copied().filter(|&f| !self.excluded.contains(&project.files[f].kind)).collect();
        let (sender, receiver) = channel();
        let progress = Progress::default();
        let (project, ctx, thread_progress) = (project.clone(), ctx.clone(), progress.clone());
        std::thread::spawn(move || {
            let result = Preferences::with_threads(threads, || export_checked(&project, &files, &folder, &options, &thread_progress));
            let _ = sender.send(result.map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        self.state = State::Running(progress, receiver);
    }
}

/// The names of the steps of an export come from other crates, which only know English.
fn step_name(step: &str, words: Words) -> &str {
    match step {
        "Writing files" => words.pick("Writing files", "Đang ghi file"),
        "Preparing the C# compiler" => words.pick("Preparing the C# compiler", "Đang chuẩn bị trình biên dịch C#"),
        "Reading scripts" => words.pick("Reading scripts", "Đang đọc script"),
        "Compiling scripts" => words.pick("Compiling scripts", "Đang compile script"),
        _ => step,
    }
}

/// Tells whether the scripts compile.
fn show_check(ui: &mut Ui, check: &Check, words: Words, palette: &Palette) {
    ui.add_space(6.0);
    match check {
        Check::None => {}
        Check::NoEditor => {
            ui.weak(words.pick(
                "No Unity editor was found, so the scripts were not compiled. You can choose one in the settings.",
                "Không tìm thấy Unity Editor nên chưa compile thử script. Bạn có thể chọn trong cài đặt.",
            ));
        }
        Check::Failed(error) => {
            ui.colored_label(
                palette.error,
                format!("{} {error}", words.pick("The scripts were not compiled:", "Chưa compile được script:")),
            );
        }
        Check::Done(outcome) if outcome.found == 0 => {
            ui.label(format!("{} Unity {}.", words.pick("The scripts compile with", "Script compile được bằng"), outcome.version));
        }
        Check::Done(outcome) => {
            let (statements, methods) = (number(outcome.statements), number(outcome.methods));
            ui.label(match words {
                Words::Vietnamese => format!(
                    "Đã compile script bằng Unity {}. {statements} câu lệnh và {methods} hàm bị lỗi đã được chuyển thành comment.",
                    outcome.version
                ),
                _ => format!(
                    "The scripts were compiled with Unity {}. {statements} statements and {methods} methods with errors became comments.",
                    outcome.version
                ),
            });
            ui.weak(words.pick("Search for \"Does not compile\" to find them.", "Tìm \"Does not compile\" để xem các chỗ đó."));
            if !outcome.left.is_empty() {
                let text = words.pick("errors are left:", "lỗi còn lại:");
                ui.colored_label(palette.error, format!("{} {text}", number(outcome.left.len())));
                egui::ScrollArea::vertical().id_salt("left").max_height(120.0).show(ui, |ui| {
                    outcome.left.iter().take(500).for_each(|error| {
                        ui.weak(error);
                    });
                });
            }
        }
    }
}

pub fn choose_folder(start: Option<&PathBuf>) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new();
    let dialog = if let Some(start) = start.filter(|s| s.is_dir()) { dialog.set_directory(start) } else { dialog };
    dialog.pick_folder()
}

pub fn open_folder(folder: &PathBuf) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(folder).spawn();
}

pub fn kind_name(kind: FileKind, words: Words) -> &'static str {
    match kind {
        FileKind::Scene => words.pick("Scenes", "Scene"),
        FileKind::Prefab => words.pick("Prefabs", "Prefab"),
        FileKind::Asset => words.pick("Other assets", "Asset khác"),
        FileKind::Material => words.pick("Materials", "Material"),
        FileKind::Mesh => words.pick("Meshes", "Mesh"),
        FileKind::Texture => words.pick("Textures", "Texture"),
        FileKind::Sprite => words.pick("Sprites", "Sprite"),
        FileKind::Audio => words.pick("Sounds", "Âm thanh"),
        FileKind::Video => words.pick("Videos", "Video"),
        FileKind::Font => words.pick("Fonts", "Font"),
        FileKind::Text => words.pick("Texts", "Văn bản"),
        FileKind::Shader => words.pick("Shaders", "Shader"),
        FileKind::Script => words.pick("Scripts", "Script"),
        FileKind::Assembly => words.pick("Assemblies", "Assembly"),
        FileKind::Settings => words.pick("Project settings", "Cài đặt project"),
        FileKind::Project => words.pick("Project files", "File của project"),
    }
}
