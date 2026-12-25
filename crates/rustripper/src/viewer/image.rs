//! Shows textures and sprites, which can be enlarged and moved.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, ColorImage, Mesh, Rect, Sense, Shape, TextureHandle, TextureOptions, TextureWrapMode, Ui, Vec2, pos2, vec2,
};
use ripper_core::texture::Image;

use crate::language::Words;
use crate::theme::Palette;

pub struct ImageView {
    image: Arc<Image>,
    texture: Option<TextureHandle>,
    channel: Channel,
    /// Screen points for each pixel. Nothing means that the image fills the view.
    zoom: Option<f32>,
    offset: Vec2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Channel {
    All,
    Color,
    Alpha,
}

impl ImageView {
    pub fn new(image: Arc<Image>) -> Self {
        Self { image, texture: None, channel: Channel::All, zoom: None, offset: Vec2::ZERO }
    }

    fn load(&self, ui: &Ui) -> TextureHandle {
        let limit = ui.input(|i| i.max_texture_side).max(1);
        let (width, height) = (self.image.width, self.image.height);
        // Graphics cards have a limit for the size.
        let step = width.max(height).div_ceil(limit).max(1);
        let size = [(width / step).max(1), (height / step).max(1)];
        let source = self.image.pixels.as_chunks::<4>().0;
        let pixels = (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y))).map(|(x, y)| {
            let [r, g, b, a] = source[y * step * width + x * step];
            match self.channel {
                Channel::All => Color32::from_rgba_unmultiplied(r, g, b, a),
                Channel::Color => Color32::from_rgb(r, g, b),
                Channel::Alpha => Color32::from_gray(a),
            }
        });
        let options = TextureOptions { magnification: egui::TextureFilter::Nearest, ..TextureOptions::LINEAR };
        ui.ctx().load_texture("image", ColorImage::new(size, pixels.collect()), options)
    }

    pub fn show(&mut self, ui: &mut Ui, palette: &Palette, words: Words) {
        if self.image.width == 0 || self.image.height == 0 {
            ui.weak(words.pick("The image is empty.", "Ảnh trống."));
            return;
        }
        ui.horizontal(|ui| {
            let old = self.channel;
            for (channel, name) in [(Channel::All, "RGBA"), (Channel::Color, "RGB"), (Channel::Alpha, "Alpha")] {
                ui.selectable_value(&mut self.channel, channel, name);
            }
            if old != self.channel {
                self.texture = None;
            }
            ui.separator();
            if ui.button(words.pick("Fit", "Vừa khung")).clicked() {
                self.zoom = None;
                self.offset = Vec2::ZERO;
            }
            if ui.button("1:1").clicked() {
                self.zoom = Some(1.0 / ui.ctx().pixels_per_point());
                self.offset = Vec2::ZERO;
            }
            let percent = self.zoom.map(|z| format!("{:.0}%", z * ui.ctx().pixels_per_point() * 100.0));
            ui.weak(format!("{} × {}   {}", self.image.width, self.image.height, percent.unwrap_or_default()));
        });
        let texture = match &self.texture {
            Some(texture) => texture.clone(),
            None => self.texture.insert(self.load(ui)).clone(),
        };
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let size = vec2(self.image.width as f32, self.image.height as f32);
        let fitting = ((rect.width() - 24.0) / size.x).min((rect.height() - 24.0) / size.y).max(1e-3);
        // Small images are not enlarged too much at first.
        let mut zoom = self.zoom.unwrap_or(fitting.min(8.0));
        self.offset += response.drag_delta();
        if response.double_clicked() {
            self.zoom = None;
            self.offset = Vec2::ZERO;
        } else if let Some(pointer) = response.hover_pos() {
            let scroll = ui.input(|i| i.smooth_scroll_delta().y + (i.zoom_delta() - 1.0) * 300.0);
            if scroll != 0.0 {
                let changed = (zoom * (scroll / 240.0).exp()).clamp(0.02, 128.0);
                // The point below the pointer stays where it is.
                let distance = pointer - rect.center() - self.offset;
                self.offset += distance * (1.0 - changed / zoom);
                zoom = changed;
                self.zoom = Some(changed);
            }
        }
        let place = Rect::from_center_size(rect.center() + self.offset, size * zoom);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 6.0, palette.panel);
        paint_squares(ui, &painter, place.intersect(rect), palette);
        painter.image(texture.id(), place, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        painter.rect_stroke(place, 0.0, egui::Stroke::new(1.0, palette.border), egui::StrokeKind::Outside);
    }
}

/// A pattern of squares, which can be seen through transparent parts.
fn paint_squares(ui: &Ui, painter: &egui::Painter, rect: Rect, palette: &Palette) {
    if !rect.is_positive() {
        return;
    }
    let id = egui::Id::unique("squares").with(ui.visuals().dark_mode);
    let texture = ui.data_mut(|d| d.get_temp::<TextureHandle>(id)).unwrap_or_else(|| {
        let (a, b) = (palette.border, palette.hover);
        let options = TextureOptions { wrap_mode: TextureWrapMode::Repeat, ..TextureOptions::NEAREST };
        let texture = ui.ctx().load_texture("squares", ColorImage::new([2, 2], vec![a, b, b, a]), options);
        ui.data_mut(|d| d.insert_temp(id, texture.clone()));
        texture
    });
    let mut mesh = Mesh::with_texture(texture.id());
    mesh.add_rect_with_uv(rect, Rect::from_min_size(pos2(0.0, 0.0), rect.size() / 20.0), Color32::WHITE);
    painter.add(Shape::mesh(mesh));
}
