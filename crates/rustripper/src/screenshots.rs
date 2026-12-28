//! Saves pictures of the window. `RUSTRIPPER_PICTURES` has a folder and the shown files, which are separated by `|`.
//! The number of a tab can follow the path of a file after `#`, and the line in the middle of the picture after `@`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, ColorImage, ScreenshotCallback, ViewportCommand};

use crate::app::App;

pub struct Photographer {
    app: App,
    folder: PathBuf,
    wanted: Vec<String>,
    next: usize,
    /// Pictures are taken after some frames, when everything is loaded.
    frames: usize,
    pictures: (Sender<Arc<ColorImage>>, Receiver<Arc<ColorImage>>),
}

const WAITING: usize = 45;

impl Photographer {
    pub fn new(app: App) -> Self {
        let text = std::env::var("RUSTRIPPER_PICTURES").unwrap_or_default();
        let mut parts = text.split('|').map(str::to_owned);
        Self { app, folder: parts.next().unwrap_or_default().into(), wanted: parts.collect(), next: 0, frames: 0, pictures: channel() }
    }
}

impl eframe::App for Photographer {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.app.is_loading() {
            if self.frames == 0
                && let Some(wanted) = self.wanted.get(self.next)
            {
                let wanted = wanted.split_once('@').map_or(wanted.as_str(), |(file, _)| file);
                let (path, tab) = wanted.rsplit_once('#').unwrap_or((wanted, "0"));
                if !self.app.go_to(&ctx, path, tab.parse().unwrap_or(0)) {
                    println!("{path} is missing");
                }
            }
            self.frames += 1;
            if self.frames == WAITING / 2
                && let Some((_, line)) = self.wanted.get(self.next).and_then(|wanted| wanted.split_once('@'))
            {
                self.app.show_line(line.parse().unwrap_or(0));
            }
            if self.frames == WAITING {
                let sender = self.pictures.0.clone();
                let callback = ScreenshotCallback::new(move |picture| drop(sender.send(picture)));
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(callback));
            }
        }
        self.app.ui(ui, frame);
        if let Ok(picture) = self.pictures.1.try_recv() {
            let path = self.folder.join(format!("{}.png", self.next));
            let pixels: Vec<u8> = picture.pixels().iter().flat_map(|p| p.to_array()).collect();
            if let Err(error) = image::save_buffer(&path, &pixels, picture.width() as u32, picture.height() as u32, image::ColorType::Rgba8)
            {
                println!("{}: {error}", path.display());
            }
            self.next += 1;
            self.frames = 0;
            if self.next >= self.wanted.len().max(1) {
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
        ctx.request_repaint();
    }
}
