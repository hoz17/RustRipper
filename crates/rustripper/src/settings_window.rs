//! Lets the user change how the program looks, how games are opened and what is exported. Every change is used at once.

use eframe::egui::{
    self, Align, Button, ComboBox, CursorIcon, Id, Layout, Modal, Response, RichText, ScrollArea, Sense, Slider, TextEdit, Ui, vec2,
};
use ripper_core::io::UnityVersion;
use ripper_core::options::{
    AudioFormat, Choice, Folders, ImageFormat, LuaFormat, OpenOptions, PackageSource, ScriptDetail, ShaderVariants,
};
use ripper_core::project::FileKind;

use crate::export_window::{choose_folder, kind_name, open_folder};
use crate::icons;
use crate::language::Words;
use crate::preferences::{self, CODE_SIZES, KINDS, Preferences};
use crate::theme::Palette;
use crate::update::{CAN_INSTALL, REPOSITORY, State, Updater, Version};

pub struct SettingsWindow {
    page: Page,
    /// The version of Unity while it is written, when it may not be valid yet
    version: String,
    /// Whether the button for restoring everything was clicked once
    is_resetting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    General,
    Viewing,
    Opening,
    Exporting,
    Updates,
    About,
}

/// What has to happen after the window was shown
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// The game has to be opened again to use the new choices.
    OpenAgain,
    /// The program has to start again to use the new version.
    Restart,
}

impl Page {
    pub const ALL: [Self; 6] = [Self::General, Self::Viewing, Self::Opening, Self::Exporting, Self::Updates, Self::About];

    fn name(self, words: Words) -> &'static str {
        match self {
            Self::General => words.pick("General", "Chung"),
            Self::Viewing => words.pick("Viewing files", "Xem file"),
            Self::Opening => words.pick("Opening games", "Mở game"),
            Self::Exporting => words.pick("Exporting", "Xuất file"),
            Self::Updates => words.pick("Updates", "Cập nhật"),
            Self::About => words.pick("About", "Giới thiệu"),
        }
    }
}

const SIZE: egui::Vec2 = vec2(780.0, 520.0);

impl SettingsWindow {
    pub fn new(page: Page, preferences: &Preferences) -> Self {
        let version = preferences.open.version.map(|v| v.to_string()).unwrap_or_default();
        Self { page, version, is_resetting: false }
    }

    /// Shows the window. `used` are the choices with which the shown game was opened.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        preferences: &mut Preferences,
        updater: &mut Updater,
        used: Option<&OpenOptions>,
        palette: &Palette,
    ) -> Outcome {
        let mut outcome = Outcome::Stay;
        let frame = egui::Frame::popup(&ctx.global_style()).inner_margin(0);
        let response = Modal::new(Id::unique("settings")).frame(frame).show(ctx, |ui| {
            // Small windows get a smaller one, which can be scrolled.
            let size = SIZE.min(ctx.content_rect().size() - vec2(40.0, 40.0));
            ui.set_min_size(size);
            ui.set_max_size(size);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.horizontal_top(|ui| {
                self.show_pages(ui, preferences, palette, size.y);
                ui.vertical(|ui| outcome = self.show_page(ui, preferences, updater, used, palette));
            });
        });
        if response.should_close() && outcome == Outcome::Stay { Outcome::Close } else { outcome }
    }

    /// The list on the left side
    fn show_pages(&mut self, ui: &mut Ui, preferences: &mut Preferences, palette: &Palette, height: f32) {
        let words = preferences.words;
        egui::Frame::NONE.fill(palette.background).inner_margin(12).corner_radius(6).show(ui, |ui| {
            ui.set_width(160.0);
            ui.set_height(height - 24.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(words.pick("Settings", "Cài đặt")).size(18.0).strong().color(palette.strong));
                ui.add_space(12.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                for page in Page::ALL {
                    let is_shown = self.page == page;
                    let text = RichText::new(page.name(words)).color(if is_shown { palette.strong } else { palette.text });
                    let button = Button::selectable(is_shown, (text, egui::Atom::grow())).min_size(vec2(160.0, 30.0));
                    if ui.add(button).clicked() {
                        (self.page, self.is_resetting) = (page, false);
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    let text = if self.is_resetting {
                        RichText::new(words.pick("Click again to restore", "Bấm lần nữa để đặt lại")).color(palette.error)
                    } else {
                        RichText::new(words.pick("Restore defaults", "Đặt lại mặc định"))
                    };
                    let hint = words.pick(
                        "Resets all pages. The language and the list of recent games stay.",
                        "Đặt lại mọi trang. Ngôn ngữ và danh sách game gần đây được giữ nguyên.",
                    );
                    if ui.add(Button::new(text).min_size(vec2(160.0, 28.0))).on_hover_text(hint).clicked() {
                        if self.is_resetting {
                            preferences.reset();
                            self.version.clear();
                        }
                        self.is_resetting = !self.is_resetting;
                    }
                });
            });
        });
    }

    fn show_page(
        &mut self,
        ui: &mut Ui,
        preferences: &mut Preferences,
        updater: &mut Updater,
        used: Option<&OpenOptions>,
        palette: &Palette,
    ) -> Outcome {
        let words = preferences.words;
        let mut outcome = Outcome::Stay;
        let margin = egui::Margin { left: 22, right: 14, top: 12, bottom: 12 };
        egui::Frame::NONE.inner_margin(margin).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(self.page.name(words)).size(17.0).strong().color(palette.strong));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::button(ui, icons::Symbol::Close, words.pick("Close (Esc)", "Đóng (Esc)")).clicked() {
                        outcome = Outcome::Close;
                    }
                });
            });
            ui.add_space(6.0);
            if self.page == Page::Opening && used.is_some_and(|used| *used != preferences.open) {
                outcome = show_notice(ui, words, palette).unwrap_or(outcome);
            }
            ScrollArea::vertical().auto_shrink(false).id_salt(self.page as usize).show(ui, |ui| {
                ui.set_width(ui.available_width() - 12.0);
                let mut rows = Rows { ui, palette, words };
                match self.page {
                    Page::General => show_general(&mut rows, preferences),
                    Page::Viewing => show_viewing(&mut rows, preferences),
                    Page::Opening => self.show_opening(&mut rows, preferences),
                    Page::Exporting => show_exporting(&mut rows, preferences),
                    Page::Updates => outcome = show_updates(&mut rows, preferences, updater).unwrap_or(outcome),
                    Page::About => show_about(&mut rows),
                }
            });
        });
        outcome
    }

    fn show_opening(&mut self, rows: &mut Rows, preferences: &mut Preferences) {
        let open = &mut preferences.open;
        rows.choice(
            ["Scripts", "Script"],
            [
                "The code of methods comes from the .NET assemblies, or is recovered from the ARM64 program of IL2CPP games.",
                "Code của method lấy từ assembly .NET, hoặc khôi phục từ chương trình ARM64 của game IL2CPP.",
            ],
            &mut open.scripts,
            |detail, words| match detail {
                ScriptDetail::Full => words.pick("With code", "Có code"),
                ScriptDetail::Declarations => words.pick("Declarations only", "Chỉ khai báo"),
                ScriptDetail::None => words.pick("No scripts", "Không có script"),
            },
        );
        rows.choice(
            ["Unity packages", "Package của Unity"],
            [
                "Original packages are used instead of restored code if they fit. Unity downloads them when it opens the project.",
                "Dùng package gốc thay cho code được rã nếu khớp với game. Unity sẽ tải chúng khi mở project.",
            ],
            &mut open.packages,
            |packages, words| match packages {
                PackageSource::Original => words.pick("Original", "Bản gốc"),
                PackageSource::Installed => words.pick("Only those of the editor", "Chỉ bản có sẵn trong Editor"),
                PackageSource::Game => words.pick("From the game", "Lấy từ game"),
            },
        );
        rows.choice(
            ["Folders of asset bundles", "Thư mục của asset bundle"],
            ["Bundles often know where an asset was in the original project.", "Bundle thường có ghi vị trí của asset trong project gốc."],
            &mut open.folders,
            |folders, words| match folders {
                Folders::Original => words.pick("Original folders", "Thư mục gốc"),
                Folders::Types => words.pick("By type", "Theo loại"),
            },
        );
        let (version, words, palette) = (&mut self.version, rows.words, rows.palette);
        let parsed = version.trim().parse::<UnityVersion>();
        let is_wrong = parsed.is_err() && !version.trim().is_empty();
        rows.row(
            ["Unity version", "Phiên bản Unity"],
            [
                "Only used for games and bundles whose files do not contain their version.",
                "Chỉ dùng cho game và bundle mà file không ghi phiên bản.",
            ],
            |ui| {
                let field = TextEdit::singleline(version).hint_text("2022.3.0f1").desired_width(120.0);
                let field = if is_wrong { field.text_color(palette.error) } else { field };
                let response = ui.add(field);
                if response.changed() {
                    let text = version.trim();
                    if text.is_empty() {
                        open.version = None;
                    } else if let Ok(version) = text.parse() {
                        open.version = Some(version);
                    }
                }
                if is_wrong {
                    response.on_hover_text(words.pick("This is not a version of Unity", "Đây không phải phiên bản Unity"))
                } else {
                    response
                }
            },
        );
        rows.row(
            ["Key for encrypted files", "Khóa cho file mã hóa"],
            [
                "Only needed if the status bar says that bundles cannot be read. Text, hexadecimal digits or Base64.",
                "Chỉ cần khi thanh trạng thái báo có bundle không đọc được. Dạng chữ, số hex hoặc Base64.",
            ],
            |ui| {
                let mut key = open.key.clone().unwrap_or_default();
                let response = ui.add(TextEdit::singleline(&mut key).desired_width(200.0));
                if response.changed() {
                    open.key = Some(key).filter(|key| !key.is_empty());
                }
                response
            },
        );
        rows.toggle(
            ["Show bundles on the server", "Hiện bundle trên server"],
            [
                "After opening a game which loads asset bundles from its server. Nothing is downloaded until you choose it.",
                "Sau khi mở game có tải asset bundle từ server. App chỉ tải khi bạn chọn.",
            ],
            &mut preferences.shows_remote,
        );
    }
}

/// Says that the shown game does not use the choices yet.
fn show_notice(ui: &mut Ui, words: Words, palette: &Palette) -> Option<Outcome> {
    let mut outcome = None;
    egui::Frame::NONE.fill(palette.selection).corner_radius(6).inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(words.pick("The opened game still uses the old choices.", "Game đang mở vẫn dùng lựa chọn cũ."));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let text = RichText::new(words.pick("Open it again", "Mở lại game")).color(egui::Color32::WHITE);
                if ui.add(Button::new(text).fill(palette.accent)).clicked() {
                    outcome = Some(Outcome::OpenAgain);
                }
            });
        });
    });
    ui.add_space(6.0);
    outcome
}

fn show_general(rows: &mut Rows, preferences: &mut Preferences) {
    let (names, languages) = (["Language · Ngôn ngữ", "Ngôn ngữ · Language"], [Words::English, Words::Vietnamese]);
    rows.list(names, [""; 2], &mut preferences.words, &languages, |words, _| words.pick("English", "Tiếng Việt").to_owned());
    rows.list(["Appearance", "Giao diện"], [""; 2], &mut preferences.is_dark, &[None, Some(false), Some(true)], |is_dark, words| {
        match is_dark {
            None => words.pick("Like the system", "Theo hệ thống"),
            Some(false) => words.pick("Light", "Sáng"),
            Some(true) => words.pick("Dark", "Tối"),
        }
        .to_owned()
    });
    let zooms = [0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];
    rows.list(
        ["Size of the interface", "Cỡ giao diện"],
        ["Ctrl + and Ctrl − change it too.", "Có thể đổi bằng Ctrl + và Ctrl −."],
        &mut preferences.zoom,
        &zooms,
        |zoom, _| format!("{:.0}%", zoom * 100.0),
    );
    rows.toggle(["Open the last game at the start", "Mở lại game gần nhất khi khởi động"], [""; 2], &mut preferences.reopens_last);
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let counts: Vec<usize> = [0, 1, 2, 4, 6, 8, 12, 16, 24, 32, 48, 64].into_iter().filter(|&count| count < cores).collect();
    rows.list(
        ["Processor cores", "Số nhân CPU"],
        [
            "Fewer cores leave more for other programs, but opening and exporting take longer.",
            "Dùng ít nhân hơn thì máy đỡ nặng, nhưng mở và xuất game lâu hơn.",
        ],
        &mut preferences.threads,
        &counts,
        |count, words| if count == 0 { format!("{} ({cores})", words.pick("All", "Tất cả")) } else { count.to_string() },
    );
    let (words, recent) = (rows.words, &mut preferences.recent);
    rows.action(["Recent games", "Game gần đây"], [""; 2], |ui| {
        let button = Button::new(words.pick("Clear the list", "Xóa danh sách"));
        let response = ui.add_enabled(!recent.is_empty(), button);
        if response.clicked() {
            recent.clear();
        }
        response
    });
}

fn show_viewing(rows: &mut Rows, preferences: &mut Preferences) {
    let view = &mut preferences.view;
    rows.title(["Code and text", "Code và văn bản"]);
    let size = &mut view.code_size;
    rows.row(["Size of the letters", "Cỡ chữ"], [""; 2], |ui| {
        ui.weak(format!("{size:.0}"));
        ui.spacing_mut().slider_width = 130.0;
        ui.add(Slider::new(size, CODE_SIZES).step_by(1.0).show_value(false))
    });
    let text = RichText::new("transform.position += speed * Time.deltaTime;").monospace().size(view.code_size).color(rows.palette.text);
    egui::Frame::NONE.fill(rows.palette.background).corner_radius(4).inner_margin(10).show(rows.ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(text).truncate());
    });
    rows.toggle(["Line numbers", "Số dòng"], [""; 2], &mut view.has_line_numbers);
    rows.title(["Sounds and videos", "Âm thanh và video"]);
    rows.toggle(["Play when selected", "Tự phát khi chọn"], [""; 2], &mut view.starts_playing);
    rows.toggle(["Repeat", "Lặp lại"], [""; 2], &mut view.repeats);
    let volume = &mut view.volume;
    rows.row(["Volume", "Âm lượng"], [""; 2], |ui| {
        ui.weak(format!("{:.0}%", *volume * 100.0));
        ui.spacing_mut().slider_width = 130.0;
        ui.add(Slider::new(volume, 0.0..=1.0).show_value(false))
    });
    rows.title(["3D models", "Model 3D"]);
    rows.toggle(["Grid", "Lưới"], [""; 2], &mut view.has_grid);
}

fn show_exporting(rows: &mut Rows, preferences: &mut Preferences) {
    let words = rows.words;
    let export = &mut preferences.export;
    rows.title(["Formats", "Định dạng"]);
    rows.choice(
        ["Textures", "Texture"],
        ["JPEG is only used for textures without transparent parts.", "JPEG chỉ dùng cho texture không có phần trong suốt."],
        &mut export.images,
        |format, _| match format {
            ImageFormat::Png => "PNG",
            ImageFormat::Tga => "TGA",
            ImageFormat::Bmp => "BMP",
            ImageFormat::Jpeg => "JPEG",
        },
    );
    rows.choice(
        ["Sounds", "Âm thanh"],
        ["The original format is mostly OGG, which is much smaller than WAV.", "Định dạng gốc thường là OGG, nhẹ hơn WAV nhiều."],
        &mut export.audio,
        |format, words| match format {
            AudioFormat::Original => words.pick("Original", "Gốc"),
            AudioFormat::Wav => "WAV",
        },
    );
    rows.choice(
        ["Shader variants", "Biến thể shader"],
        [
            "A game has many compiled forms of each shader, one for each combination of keywords. All of them can make very long files.",
            "Mỗi shader trong game có nhiều bản đã biên dịch, mỗi tổ hợp từ khóa một bản. Ghi tất cả có thể làm file rất dài.",
        ],
        &mut export.shaders,
        |variants, words| match variants {
            ShaderVariants::One => words.pick("Only the simplest", "Chỉ bản đơn giản nhất"),
            ShaderVariants::Keywords => words.pick("One for each keyword", "Mỗi từ khóa một bản"),
            ShaderVariants::All => words.pick("All", "Tất cả"),
        },
    );
    rows.choice(
        ["Lua files", "File Lua"],
        [
            "Games mostly contain compiled Lua files, and can change them so that other programs cannot read them.",
            "Lua trong game thường đã được biên dịch, và có thể bị sửa để công cụ khác không đọc được.",
        ],
        &mut export.lua,
        |format, words| match format {
            LuaFormat::Source => words.pick("Source code", "Mã nguồn"),
            LuaFormat::Bytecode => words.pick("Normal bytecode", "Bytecode chuẩn"),
            LuaFormat::Original => words.pick("As in the game", "Giữ như trong game"),
        },
    );
    rows.title(["Scripts", "Script"]);
    rows.toggle(
        ["Make scripts compile", "Sửa script để compile được"],
        [
            "Compiles them with your Unity editor after an export of all scripts. Code with errors becomes comments.",
            "Compile bằng Unity trên máy sau khi xuất toàn bộ script. Chỗ nào lỗi sẽ thành comment.",
        ],
        &mut export.checks_scripts,
    );
    let editor = &mut export.editor;
    let description = editor.as_ref().map(|f| f.display().to_string());
    let description = description.as_deref().unwrap_or(words.pick("Found through Unity Hub", "Tự tìm qua Unity Hub"));
    rows.row(["Unity editor", "Unity Editor"], [description; 2], |ui| {
        ui.horizontal(|ui| {
            let response = ui.button(words.pick("Choose…", "Chọn…"));
            if response.clicked()
                && let Some(chosen) = choose_folder(editor.as_ref())
            {
                *editor = Some(chosen);
            }
            if editor.is_some() && ui.button(words.pick("Automatic", "Tự động")).clicked() {
                *editor = None;
            }
            response
        })
        .inner
    });
    rows.title(["Files", "File"]);
    rows.toggle(
        ["Files for Unity (.meta)", "File cho Unity (.meta)"],
        [
            "Without them, scenes and prefabs lose their textures, scripts and other assets in Unity.",
            "Nếu thiếu, scene và prefab sẽ mất texture, script và các asset khác khi mở trong Unity.",
        ],
        &mut export.has_meta_files,
    );
    rows.toggle(
        ["Sprites as PNG", "Sprite dạng PNG"],
        ["Also cuts out each sprite into the folder Extra.", "Cắt thêm từng sprite thành ảnh riêng, đặt trong thư mục Extra."],
        &mut export.has_sprite_images,
    );
    rows.toggle(
        ["Meshes as OBJ", "Mesh dạng OBJ"],
        [
            "Also writes models for Blender and other programs into the folder Extra.",
            "Ghi thêm model cho Blender và các phần mềm khác, đặt trong thư mục Extra.",
        ],
        &mut export.has_mesh_models,
    );
    rows.title(["Export window", "Cửa sổ xuất file"]);
    let folder = &mut preferences.export_folder;
    let description = folder.as_ref().map(|f| f.display().to_string());
    let description = description.as_deref().unwrap_or(words.pick("Not chosen yet", "Chưa chọn"));
    rows.row(["Folder", "Thư mục"], [description; 2], |ui| {
        let response = ui.button(words.pick("Choose…", "Chọn…"));
        if response.clicked()
            && let Some(chosen) = choose_folder(folder.as_ref())
        {
            *folder = Some(chosen);
        }
        response
    });
    rows.toggle(["Open the folder after an export", "Mở thư mục sau khi xuất"], [""; 2], &mut preferences.shows_exported);
    let (excluded, palette) = (&mut preferences.excluded, rows.palette);
    rows.ui.add_space(8.0);
    rows.ui.label(words.pick("Files which are selected at first", "Các loại file được chọn sẵn"));
    rows.ui.add_space(4.0);
    egui::Grid::new("default kinds").num_columns(3).min_col_width(168.0).spacing(vec2(0.0, 2.0)).show(rows.ui, |ui| {
        for (index, (kind, _)) in KINDS.into_iter().enumerate() {
            show_kind(ui, kind, excluded, words, palette);
            if index % 3 == 2 {
                ui.end_row();
            }
        }
    });
}

fn show_kind(ui: &mut Ui, kind: FileKind, excluded: &mut Vec<FileKind>, words: Words, palette: &Palette) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let mut is_wanted = !excluded.contains(&kind);
        if ui.checkbox(&mut is_wanted, kind_name(kind, words)).changed() {
            excluded.retain(|k| *k != kind);
            if !is_wanted {
                excluded.push(kind);
            }
        }
        let (rect, _) = ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
        icons::file(ui.painter(), rect, kind, palette);
    });
}

fn show_updates(rows: &mut Rows, preferences: &mut Preferences, updater: &mut Updater) -> Option<Outcome> {
    let (words, palette) = (rows.words, rows.palette);
    rows.toggle(
        ["Check when the program opens", "Kiểm tra khi mở app"],
        [
            "Asks GitHub once. A new version is only downloaded when you click, and nothing runs after the window is closed.",
            "Hỏi GitHub một lần. Bản mới chỉ được tải khi bạn bấm, và không có gì chạy sau khi đóng cửa sổ.",
        ],
        &mut preferences.checks_updates,
    );
    let megabytes = |size: u64| format!("{:.1} MB", size as f64 / 1e6);
    let status = match &updater.state {
        State::Unknown => String::new(),
        State::Checking => words.pick("Checking…", "Đang kiểm tra…").to_owned(),
        State::Newest => words.pick("This is the newest version.", "Đây là bản mới nhất.").to_owned(),
        State::Available(new) => {
            format!("{} {} ({})", words.pick("There is a new version:", "Có bản mới:"), new.version, megabytes(new.size))
        }
        State::Loading(new) => {
            let loaded = megabytes((new.size as f64 * f64::from(updater.part_loaded())) as u64);
            format!("{} {}: {loaded} / {}", words.pick("Downloading", "Đang tải"), new.version, megabytes(new.size))
        }
        State::Installed(version) => match words {
            Words::English => format!("Version {version} is installed. It is used after the program has started again."),
            Words::Vietnamese => format!("Đã cài bản {version}. Khởi động lại app để dùng."),
        },
        State::Failed(error) => error.clone(),
    };
    let name = [format!("Version {}", Version::current()), format!("Phiên bản {}", Version::current())];
    let mut outcome = None;
    rows.action([&name[0], &name[1]], [&status; 2], |ui| {
        let ctx = ui.ctx().clone();
        let main = |text| Button::new(RichText::new(text).color(egui::Color32::WHITE)).fill(palette.accent);
        match &updater.state {
            State::Checking => ui.spinner(),
            State::Available(_) => {
                let text = if CAN_INSTALL { words.pick("Update", "Cập nhật") } else { words.pick("Open the page", "Mở trang tải") };
                let response = ui.add(main(text));
                if response.clicked() {
                    updater.download(&ctx);
                }
                response
            }
            State::Loading(_) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                let response = ui.button(words.pick("Cancel", "Hủy"));
                ui.add(egui::ProgressBar::new(updater.part_loaded()).desired_width(110.0).fill(palette.accent));
                if response.clicked() {
                    updater.cancel();
                }
                response
            }
            State::Installed(_) => {
                let response = ui.add(main(words.pick("Start again", "Khởi động lại")));
                if response.clicked() {
                    outcome = Some(Outcome::Restart);
                }
                response
            }
            State::Unknown | State::Newest | State::Failed(_) => {
                let response = ui.button(words.pick("Check now", "Kiểm tra ngay"));
                if response.clicked() {
                    updater.check(&ctx);
                }
                response
            }
        }
    });
    if let State::Available(new) | State::Loading(new) = &updater.state
        && !new.notes.is_empty()
    {
        rows.title(["What is new", "Có gì mới"]);
        rows.ui.add(egui::Label::new(RichText::new(&new.notes).color(palette.text)).wrap());
    }
    outcome
}

fn show_about(rows: &mut Rows) {
    let words = rows.words;
    crate::icons::logo(rows.ui, 72.0);
    rows.ui.add_space(4.0);
    rows.row(["RustRipper", "RustRipper"], ["GPL v3", "GPL v3"], |ui| ui.label(env!("CARGO_PKG_VERSION")));
    rows.action(["Source code and all versions", "Mã nguồn và mọi phiên bản"], [REPOSITORY; 2], |ui| {
        let response = ui.button(words.pick("Open the page", "Mở trang"));
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(REPOSITORY));
        }
        response
    });
    if let Some(folder) = preferences::folder() {
        let path = folder.display().to_string();
        rows.action(["Saved settings", "File cài đặt"], [&path; 2], |ui| {
            let response = ui.button(words.pick("Open the folder", "Mở thư mục"));
            if response.clicked() {
                open_folder(&folder);
            }
            response
        });
    }
}

/// Lines with a name on the left and something to change it on the right. The texts are in English and Vietnamese.
struct Rows<'a, 'p> {
    ui: &'a mut Ui,
    palette: &'p Palette,
    words: Words,
}

const CONTROL_WIDTH: f32 = 200.0;

impl Rows<'_, '_> {
    fn title(&mut self, texts: [&str; 2]) {
        self.ui.add_space(14.0);
        self.ui.label(RichText::new(self.words.pick(texts[0], texts[1])).size(12.0).strong().color(self.palette.muted));
        self.ui.add_space(2.0);
    }

    /// A line with a control which has no text of its own, and is called like the line
    fn row(&mut self, name: [&str; 2], description: [&str; 2], add: impl FnOnce(&mut Ui) -> Response) {
        self.line(name, description, |ui, label| add(ui).labelled_by(label));
    }

    /// A line with a button, whose text says what it does
    fn action(&mut self, name: [&str; 2], description: [&str; 2], add: impl FnOnce(&mut Ui) -> Response) {
        self.line(name, description, |ui, _| add(ui));
    }

    fn line(&mut self, name: [&str; 2], description: [&str; 2], add: impl FnOnce(&mut Ui, Id) -> Response) {
        let (name, description) = (self.words.pick(name[0], name[1]), self.words.pick(description[0], description[1]));
        self.ui.add_space(7.0);
        self.ui.horizontal(|ui| {
            ui.set_min_height(28.0);
            let width = ui.available_width() - CONTROL_WIDTH;
            let label = ui.vertical(|ui| {
                ui.set_width(width);
                ui.add_space(if description.is_empty() { 5.0 } else { 0.0 });
                let label = ui.label(RichText::new(name).color(self.palette.text)).id;
                if !description.is_empty() {
                    ui.add_space(2.0);
                    ui.label(RichText::new(description).size(12.0).color(self.palette.muted));
                }
                label
            });
            // Programs which read the screen to the user need to know what the control is for.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                add(ui, label.inner)
            });
        });
        self.ui.add_space(7.0);
        let (rect, _) = self.ui.allocate_exact_size(vec2(self.ui.available_width(), 1.0), Sense::hover());
        self.ui.painter().rect_filled(rect, 0.0, self.palette.border);
    }

    fn toggle(&mut self, name: [&str; 2], description: [&str; 2], value: &mut bool) {
        let (palette, label) = (self.palette, self.words.pick(name[0], name[1]));
        self.row(name, description, |ui| show_switch(ui, value, label, palette));
    }

    fn list<T: Copy + PartialEq>(
        &mut self,
        name: [&str; 2],
        description: [&str; 2],
        value: &mut T,
        values: &[T],
        text: impl Fn(T, Words) -> String,
    ) {
        let words = self.words;
        self.row(name, description, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ComboBox::from_id_salt(name[0])
                .width(170.0)
                .selected_text(text(*value, words))
                .show_ui(ui, |ui| {
                    for &choice in values {
                        ui.selectable_value(value, choice, text(choice, words));
                    }
                })
                .response
        });
    }

    fn choice<T: Choice>(&mut self, name: [&str; 2], description: [&str; 2], value: &mut T, text: impl Fn(T, Words) -> &'static str) {
        let values: Vec<T> = T::ALL.iter().map(|(choice, _)| *choice).collect();
        self.list(name, description, value, &values, |choice, words| text(choice, words).to_owned());
    }
}

fn show_switch(ui: &mut Ui, value: &mut bool, label: &str, palette: &Palette) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(38.0, 20.0), Sense::click());
    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, true, *value, label));
    let part = ui.ctx().animate_bool_responsive(response.id, *value);
    let fill = palette.border.lerp_to_gamma(palette.accent, part);
    ui.painter().rect_filled(rect, 10.0, fill);
    if response.has_focus() {
        ui.painter().rect_stroke(rect.expand(2.0), 12.0, egui::Stroke::new(1.5, palette.accent), egui::StrokeKind::Outside);
    }
    let x = egui::lerp(rect.left() + 10.0..=rect.right() - 10.0, part);
    ui.painter().circle_filled(egui::pos2(x, rect.center().y), 7.0, egui::Color32::WHITE);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    struct Shown {
        window: SettingsWindow,
        preferences: Preferences,
        updater: Updater,
        used: OpenOptions,
        outcome: Outcome,
    }

    fn open(page: Page, words: Words) -> Harness<'static, Shown> {
        let preferences = Preferences { words, recent: vec![vec!["game".into()]], ..Default::default() };
        let window = SettingsWindow::new(page, &preferences);
        let state = Shown { window, preferences, updater: Updater::new(), used: OpenOptions::default(), outcome: Outcome::Stay };
        let show = |ui: &mut Ui, state: &mut Shown| {
            let outcome = state.window.show(ui.ctx(), &mut state.preferences, &mut state.updater, Some(&state.used), &crate::theme::DARK);
            if outcome != Outcome::Stay {
                state.outcome = outcome;
            }
        };
        let mut harness = Harness::builder().with_size(vec2(1200.0, 1000.0)).allow_missing_glyphs().build_ui_state(show, state);
        harness.run();
        harness
    }

    fn click(harness: &mut Harness<Shown>, role: Role, label: &str) {
        harness.get_by_role_and_label(role, label).scroll_to_me();
        harness.run();
        harness.get_by_role_and_label(role, label).click();
        harness.run();
    }

    /// Opens a list and chooses an entry.
    fn choose(harness: &mut Harness<Shown>, list: &str, entry: &str) {
        click(harness, Role::ComboBox, list);
        click(harness, Role::Button, entry);
    }

    #[test]
    fn exports_are_changed() {
        let mut harness = open(Page::Exporting, Words::English);
        choose(&mut harness, "Textures", "TGA");
        choose(&mut harness, "Sounds", "WAV");
        click(&mut harness, Role::Switch, "Files for Unity (.meta)");
        click(&mut harness, Role::Switch, "Sprites as PNG");
        click(&mut harness, Role::CheckBox, "Scripts");
        let preferences = &harness.state().preferences;
        assert_eq!((preferences.export.images, preferences.export.audio), (ImageFormat::Tga, AudioFormat::Wav));
        assert_eq!((preferences.export.has_meta_files, preferences.export.has_sprite_images), (false, true));
        assert_eq!(preferences.excluded, [FileKind::Script]);
    }

    #[test]
    fn the_game_is_opened_again_for_new_choices() {
        let mut harness = open(Page::Opening, Words::English);
        assert!(harness.query_by_label("Open it again").is_none());
        choose(&mut harness, "Scripts", "Declarations only");
        assert_eq!(harness.state().preferences.open.scripts, ScriptDetail::Declarations);
        click(&mut harness, Role::Button, "Open it again");
        assert_eq!(harness.state().outcome, Outcome::OpenAgain);
    }

    #[test]
    fn wrong_versions_are_not_used() {
        let mut harness = open(Page::Opening, Words::English);
        for (text, version) in [("2021.3.5f1", "2021.3.5f1"), ("x", "2021.3.5f1x"), ("", "2021.3.5f1x")] {
            // The second field is for the key.
            let field = harness.get_all_by_role(Role::TextInput).next().unwrap();
            field.focus();
            if !text.is_empty() {
                field.type_text(text);
            }
            harness.run();
            assert_eq!(harness.state().window.version, version);
        }
        assert_eq!(harness.state().preferences.open.version.map(|v| v.to_string()).as_deref(), Some("2021.3.5f1"));
    }

    #[test]
    fn a_key_can_be_written() {
        let mut harness = open(Page::Opening, Words::English);
        let field = |harness: &Harness<'static, Shown>, text: &str| {
            let field = harness.get_all_by_role(Role::TextInput).last().unwrap();
            field.focus();
            field.type_text(text);
        };
        field(&harness, "secret");
        harness.run();
        assert_eq!(harness.state().preferences.open.key.as_deref(), Some("secret"));
        assert_eq!(harness.state().preferences.open.version, None);
    }

    #[test]
    fn every_page_is_shown_in_both_languages() {
        for (words, close) in [(Words::English, "Close (Esc)"), (Words::Vietnamese, "Đóng (Esc)")] {
            let mut harness = open(Page::General, words);
            for page in Page::ALL {
                click(&mut harness, Role::Button, page.name(words));
                assert_eq!(harness.state().window.page, page);
            }
            click(&mut harness, Role::Button, close);
            assert_eq!(harness.state().outcome, Outcome::Close);
        }
    }

    #[test]
    fn defaults_are_restored_with_the_second_click() {
        let mut harness = open(Page::Viewing, Words::English);
        click(&mut harness, Role::Switch, "Line numbers");
        click(&mut harness, Role::Button, "Restore defaults");
        assert!(!harness.state().preferences.view.has_line_numbers);
        click(&mut harness, Role::Button, "Click again to restore");
        assert!(harness.state().preferences.view.has_line_numbers);
        assert_eq!(harness.state().preferences.recent.len(), 1);
    }

    #[test]
    fn updates_need_a_click() {
        let mut harness = open(Page::Updates, Words::English);
        assert!(harness.state().preferences.checks_updates);
        // Showing the page does not ask for anything.
        assert!(matches!(harness.state().updater.state, State::Unknown));
        click(&mut harness, Role::Switch, "Check when the program opens");
        assert!(!harness.state().preferences.checks_updates);
        harness.state_mut().updater.state = State::Available(crate::update::Release::example());
        harness.run();
        harness.get_by_label_contains("There is a new version: 9.8.7 (12.3 MB)");
        harness.get_by_label("Everything is new.");
        harness.get_by_role_and_label(Role::Button, if CAN_INSTALL { "Update" } else { "Open the page" });
        harness.state_mut().updater.state = State::Installed("9.8.7".parse().unwrap());
        harness.run();
        click(&mut harness, Role::Button, "Start again");
        assert_eq!(harness.state().outcome, Outcome::Restart);
    }
}
