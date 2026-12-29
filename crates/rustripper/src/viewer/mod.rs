//! Shows the content of a file. Everything is loaded in another thread, so the window always reacts.

pub mod audio;
pub mod image;
pub mod model;
pub mod text;
pub mod video;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use eframe::egui::{self, FontFamily, FontId, RichText, Ui};
use rayon::prelude::*;
use ripper_core::interface::is_interface;
use ripper_core::io::Bytes;
use ripper_core::model::{Model, ModelImages, SurfaceImage};
use ripper_core::project::{FileKind, Project};
use ripper_core::texture::Image;
use ripper_core::yaml::guid_text;

use crate::highlight::Language;
use crate::language::{Words, number, size};
use crate::preferences::ViewOptions;
use crate::search::Place;
use crate::theme::Palette;
use audio::{AudioView, SoundInfo, Speaker};
use image::ImageView;
use model::ModelView;
use text::{HexView, TextView};
use video::VideoView;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Preview,
    /// The canvases of prefabs and scenes, as they are on the screen
    Interface,
    Hierarchy,
    Source,
    Meta,
    Info,
}

impl Tab {
    pub fn name(self, words: Words) -> &'static str {
        match self {
            Self::Preview => words.pick("Preview", "Xem trước"),
            Self::Interface => words.pick("Interface", "Giao diện"),
            Self::Hierarchy => words.pick("Hierarchy", "Cây đối tượng"),
            Self::Source => words.pick("Content", "Nội dung"),
            Self::Meta => ".meta",
            Self::Info => words.pick("Details", "Chi tiết"),
        }
    }
}

/// What another thread has loaded.
enum Data {
    Text(TextView),
    Image(Arc<Image>),
    Sound(SoundInfo),
    Model(Model, ModelImages),
    Font(Bytes),
    Video(Bytes, String),
    Bytes(Bytes),
}

enum View {
    Text(TextView),
    Image(ImageView),
    Audio(AudioView),
    Model(ModelView),
    Font(FontFamily, bool),
    Video(VideoView),
    Bytes(HexView),
}

enum State {
    Loading(Receiver<Result<Data, String>>),
    Ready(View),
    Failed(String),
}

pub struct FileView {
    pub file: usize,
    pub tab: Tab,
    pub tabs: Vec<Tab>,
    /// A place in the content, which is shown as soon as the content is there
    target: Option<Place>,
    states: HashMap<Tab, State>,
}

impl FileView {
    pub fn new(project: &Project, file: usize) -> Self {
        let mut tabs = match project.files[file].kind {
            FileKind::Texture | FileKind::Audio | FileKind::Video | FileKind::Font => vec![Tab::Preview],
            FileKind::Sprite | FileKind::Mesh => vec![Tab::Preview, Tab::Source],
            FileKind::Prefab | FileKind::Scene => {
                let (game, objects) = (&project.game, &project.files[file].objects);
                let mut tabs = vec![Tab::Hierarchy, Tab::Source];
                let has_interface = is_interface(game, objects);
                if has_interface {
                    tabs.insert(0, Tab::Interface);
                }
                // Interfaces without anything else have nothing to show in three dimensions.
                if !has_interface || Model::has_parts(game, objects) {
                    tabs.insert(0, Tab::Preview);
                }
                tabs
            }
            FileKind::Material => vec![Tab::Source, Tab::Preview],
            _ => vec![Tab::Source],
        };
        if project.files[file].path.starts_with("Assets/") {
            tabs.push(Tab::Meta);
        }
        tabs.push(Tab::Info);
        Self { file, tab: tabs[0], tabs, target: None, states: HashMap::new() }
    }

    /// Shows a place in the content.
    pub fn go_to(&mut self, place: Place) {
        self.tab = Tab::Source;
        self.target = Some(place);
    }

    /// The text which is shown now.
    pub fn text(&self) -> Option<&str> {
        match self.states.get(&self.tab)? {
            State::Ready(View::Text(view)) => Some(view.text()),
            _ => None,
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        project: &Arc<Project>,
        palette: &Palette,
        words: Words,
        options: &mut ViewOptions,
        speaker: &mut Speaker,
    ) {
        let (file, tab) = (self.file, self.tab);
        let state = self.states.entry(tab).or_insert_with(|| {
            let (sender, receiver) = channel();
            let (project, ctx) = (project.clone(), ui.ctx().clone());
            std::thread::spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| load(&project, file, tab)));
                let _ = sender.send(result.unwrap_or_else(|_| Err("the content could not be read".to_owned())));
                ctx.request_repaint();
            });
            State::Loading(receiver)
        });
        if let State::Loading(receiver) = state {
            match receiver.try_recv() {
                Ok(Ok(data)) => *state = State::Ready(create_view(ui, file, data)),
                Ok(Err(error)) => *state = State::Failed(error),
                Err(TryRecvError::Disconnected) => *state = State::Failed("the content could not be read".to_owned()),
                Err(TryRecvError::Empty) => {}
            }
        }
        if let (Tab::Source, State::Ready(View::Text(view))) = (tab, &mut *state)
            && let Some(place) = self.target.take()
        {
            view.mark(&place);
        }
        match state {
            State::Loading(_) => {
                ui.centered_and_justified(|ui| ui.spinner());
            }
            State::Failed(error) => {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(words.pick("Nothing to show here", "Không có gì để hiển thị")).size(16.0).strong());
                    ui.weak(error.as_str());
                });
                // Prefabs without anything visible still have other tabs.
                if matches!(tab, Tab::Preview | Tab::Interface) && self.tabs.contains(&Tab::Hierarchy) {
                    self.tab = Tab::Hierarchy;
                }
            }
            State::Ready(view) => match view {
                View::Text(view) => view.show(ui, palette, words, options),
                View::Image(view) => view.show(ui, palette, words),
                View::Audio(view) => view.show(ui, palette, words, options, speaker),
                View::Model(view) => view.show(ui, palette, words, options),
                View::Video(view) => view.show(ui, palette, words, options, speaker),
                View::Bytes(view) => view.show(ui, palette, options.code_size),
                View::Font(family, is_ready) => {
                    // New fonts can be used from the next frame on.
                    if std::mem::replace(is_ready, true) {
                        show_font(ui, family);
                    } else {
                        ui.ctx().request_repaint();
                    }
                }
            },
        }
    }

    #[cfg(feature = "screenshots")]
    pub fn show_line(&mut self, line: usize) {
        if let Some(State::Ready(View::Text(view))) = self.states.get_mut(&self.tab) {
            view.show_line(line);
        }
    }

    pub fn start_search(&mut self) {
        if let Some(State::Ready(View::Text(view))) = self.states.get_mut(&self.tab) {
            view.start_search();
        }
    }
}

/// Whether keys are meant for the content and not for a text field or a window over it.
pub fn takes_keys(ui: &Ui) -> bool {
    !ui.ctx().text_edit_focused() && ui.ctx().memory(|m| m.top_modal_layer().is_none())
}

fn create_view(ui: &Ui, file: usize, data: Data) -> View {
    match data {
        Data::Text(view) => View::Text(view),
        Data::Image(image) => View::Image(ImageView::new(image)),
        Data::Sound(info) => View::Audio(AudioView::new(info)),
        Data::Model(model, images) => View::Model(ModelView::new(model, images)),
        Data::Bytes(data) => View::Bytes(HexView::new(data)),
        Data::Video(data, extension) => View::Video(VideoView::new(data, &extension)),
        Data::Font(data) => {
            let name = format!("preview {file}");
            let family = FontFamily::Name(name.as_str().into());
            let families =
                vec![egui::epaint::text::InsertFontFamily { family: family.clone(), priority: egui::epaint::text::FontPriority::Highest }];
            ui.ctx().add_font(egui::epaint::text::FontInsert::new(&name, egui::FontData::from_owned(data.to_vec()), families));
            View::Font(family, false)
        }
    }
}

fn show_font(ui: &mut Ui, family: &FontFamily) {
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.add_space(8.0);
        for size in [48.0, 32.0, 24.0, 18.0, 14.0] {
            for text in [
                "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
                "abcdefghijklmnopqrstuvwxyz 0123456789",
                "The quick brown fox jumps over the lazy dog. !?&@#%()",
            ] {
                ui.label(RichText::new(text).font(FontId::new(size, family.clone())));
            }
            ui.add_space(10.0);
        }
    });
}

/// The content of a file, or its bytes if it is not a text
pub fn source(project: &Project, index: usize) -> Result<Result<String, Bytes>, String> {
    if project.files[index].kind == FileKind::Sprite {
        return project.yaml(index).map(Ok).map_err(|e| e.to_string());
    }
    let data = project.content(index).map_err(|e| e.to_string())?;
    Ok(match String::from_utf8(data.to_vec()) {
        Ok(content) if !content.contains('\0') => Ok(content),
        _ => Err(data),
    })
}

fn load(project: &Project, index: usize, tab: Tab) -> Result<Data, String> {
    let file = &project.files[index];
    let text = |text: String, language| Ok(Data::Text(TextView::new(text, language)));
    match tab {
        Tab::Meta => return text(project.meta(index), Language::Yaml),
        Tab::Info => return text(details(project, index), Language::Yaml),
        Tab::Hierarchy => return text(ripper_core::outline::outline(&project.game, &file.objects), Language::Plain),
        Tab::Source => {
            let language = if file.kind == FileKind::Sprite { Language::Yaml } else { Language::from_path(&file.path) };
            return match source(project, index)? {
                Ok(content) => text(content, language),
                Err(data) => Ok(Data::Bytes(data)),
            };
        }
        Tab::Interface => {
            let image = ripper_core::interface::draw(project, &file.objects).map_err(|e| e.to_string())?;
            return Ok(Data::Image(Arc::new(image)));
        }
        Tab::Preview => {}
    }
    let main = || file.main.ok_or_else(|| "the file has no content".to_owned());
    match file.kind {
        FileKind::Texture => Ok(Data::Image(project.texture(main()?).map_err(|e| e.to_string())?)),
        FileKind::Sprite => Ok(Data::Image(Arc::new(project.sprite(main()?).map_err(|e| e.to_string())?))),
        FileKind::Audio => {
            let sound = ripper_core::audio::read_audio_clip(&project.game, main()?).map_err(|e| e.to_string())?;
            Ok(Data::Sound(SoundInfo::read(sound.data, sound.extension)?))
        }
        FileKind::Video => {
            let (extension, data) = ripper_core::project::read_video(&project.game, main()?).map_err(|e| e.to_string())?;
            Ok(Data::Video(data, extension))
        }
        FileKind::Mesh => with_images(project, Model::from_mesh(&project.game, main()?).map_err(|e| e.to_string())?),
        FileKind::Material => with_images(project, Model::ball(&project.game, main()?)),
        FileKind::Prefab | FileKind::Scene => {
            with_images(project, Model::from_objects(&project.game, &file.objects).map_err(|e| e.to_string())?)
        }
        FileKind::Font => {
            let data = project.content(index).map_err(|e| e.to_string())?;
            // The library for text stops the program if a font is broken.
            match skrifa::FontRef::from_index(&data, 0) {
                Ok(font) if skrifa::MetadataProvider::charmap(&font).has_map() => Ok(Data::Font(data)),
                Ok(_) => Err("the font has no letters".to_owned()),
                Err(error) => Err(error.to_string()),
            }
        }
        _ => Ok(Data::Bytes(project.content(index).map_err(|e| e.to_string())?)),
    }
}

fn with_images(project: &Project, model: Model) -> Result<Data, String> {
    let images: Vec<SurfaceImage> = model.images().into_iter().collect();
    let images: ModelImages = images
        .into_par_iter()
        .filter_map(|image| {
            let content = match image {
                SurfaceImage::Texture(id) => project.texture(id).ok()?,
                SurfaceImage::Sprite(id) => Arc::new(project.sprite(id).ok()?),
            };
            Some((image, content))
        })
        .collect();
    Ok(Data::Model(model, images))
}

/// Facts about a file and the objects in it.
fn details(project: &Project, index: usize) -> String {
    let (file, game) = (&project.files[index], &project.game);
    let mut text = format!("path: {}\nkind: {:?}\nguid: {}\n", file.path, file.kind, guid_text(file.guid));
    if let Some(bundle) = &file.bundle {
        text += &format!("bundle: {bundle}\n");
    }
    if let Ok(data) = project.content(index) {
        text += &format!("size: {}\n", size(data.len()));
    }
    text += &format!("objects: {}\n", number(file.objects.len()));
    for &id in file.objects.iter().take(10_000) {
        let bytes = game.data(id).map_or(0, |d| d.len());
        text += &format!(
            "  - class: {}\n    path id: {}\n    source: {}\n    bytes: {bytes}\n",
            game.class_name(game.class_id(id)),
            game.path_id(id),
            game.file(id).path
        );
    }
    text
}
