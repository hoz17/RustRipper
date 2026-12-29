//! Small pictures which are drawn with lines, so that they are sharp in every size.

use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use ripper_core::project::FileKind;

use crate::theme::Palette;

pub fn chevron(painter: &Painter, center: Pos2, is_open: bool, color: Color32) {
    let points = if is_open { [(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)] } else { [(-2.0, -4.0), (2.0, 0.0), (-2.0, 4.0)] };
    let points = points.map(|(x, y)| center + vec2(x, y)).to_vec();
    painter.add(Shape::line(points, Stroke::new(1.5, color)));
}

pub fn folder(painter: &Painter, rect: Rect, is_open: bool, palette: &Palette) {
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * (rect.width() / 16.0);
    let color = palette.folder;
    painter.rect_filled(Rect::from_min_max(at(1.0, 2.5), at(7.5, 6.0)), 1.5, color);
    painter.rect_filled(Rect::from_min_max(at(1.0, 4.0), at(15.0, 13.5)), 1.5, color);
    if is_open {
        let front = vec![at(3.6, 7.0), at(16.0, 7.0), at(14.0, 13.5), at(1.2, 13.5)];
        painter.add(Shape::convex_polygon(front, color.lerp_to_gamma(palette.strong, 0.35), Stroke::NONE));
    }
}

pub fn kind_color(kind: FileKind) -> Color32 {
    let (r, g, b) = match kind {
        FileKind::Scene => (0xE3, 0x7B, 0x40),
        FileKind::Prefab => (0x4B, 0x9C, 0xF5),
        FileKind::Asset => (0x8A, 0x94, 0xA3),
        FileKind::Material => (0xC4, 0x6A, 0xD9),
        FileKind::Mesh => (0x35, 0xA8, 0xA0),
        FileKind::Texture => (0x3F, 0xB1, 0x5F),
        FileKind::Sprite => (0x7C, 0xB3, 0x42),
        FileKind::Audio => (0xE0, 0x55, 0x7D),
        FileKind::Video => (0xD6, 0x45, 0x45),
        FileKind::Font => (0xB3, 0x8B, 0x2D),
        FileKind::Text => (0x7D, 0x8B, 0x99),
        FileKind::Shader => (0x9A, 0x6C, 0xF0),
        FileKind::Script => (0x3D, 0xA6, 0x4E),
        FileKind::Assembly => (0x8E, 0x6E, 0x5B),
        FileKind::Settings | FileKind::Project => (0x7A, 0x86, 0x94),
    };
    Color32::from_rgb(r, g, b)
}

pub fn file(painter: &Painter, rect: Rect, kind: FileKind, palette: &Palette) {
    let scale = rect.width() / 16.0;
    let at = |x: f32, y: f32| rect.min + vec2(x, y) * scale;
    let color = kind_color(kind);
    let stroke = Stroke::new(1.4 * scale, color);
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(points.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    };
    let outline = |points: &[(f32, f32)]| {
        painter.add(Shape::closed_line(points.iter().map(|&(x, y)| at(x, y)).collect(), stroke));
    };
    let frame = |from: (f32, f32), to: (f32, f32)| {
        painter.rect_stroke(Rect::from_min_max(at(from.0, from.1), at(to.0, to.1)), 2.0 * scale, stroke, StrokeKind::Middle);
    };
    match kind {
        FileKind::Prefab | FileKind::Mesh => {
            outline(&[(8.0, 1.5), (14.0, 4.8), (14.0, 11.2), (8.0, 14.5), (2.0, 11.2), (2.0, 4.8)]);
            line(&[(2.0, 4.8), (8.0, 8.0), (14.0, 4.8)]);
            line(&[(8.0, 8.0), (8.0, 14.5)]);
        }
        FileKind::Scene => {
            outline(&[(8.0, 2.0), (14.5, 5.5), (8.0, 9.0), (1.5, 5.5)]);
            line(&[(1.5, 9.5), (8.0, 13.5), (14.5, 9.5)]);
        }
        FileKind::Texture | FileKind::Sprite => {
            frame((1.8, 2.5), (14.2, 13.5));
            painter.circle_filled(at(5.3, 6.0), 1.4 * scale, color);
            line(&[(3.0, 12.0), (7.0, 8.5), (9.0, 10.5), (11.5, 7.5), (13.5, 10.5)]);
        }
        FileKind::Audio => {
            line(&[(6.0, 12.0), (6.0, 3.5), (13.0, 2.0), (13.0, 10.5)]);
            painter.circle_filled(at(4.4, 12.2), 2.0 * scale, color);
            painter.circle_filled(at(11.4, 10.8), 2.0 * scale, color);
        }
        FileKind::Video => {
            frame((1.8, 3.0), (14.2, 13.0));
            let triangle = [(6.3, 5.3), (11.0, 8.0), (6.3, 10.7)].map(|(x, y)| at(x, y)).to_vec();
            painter.add(Shape::convex_polygon(triangle, color, Stroke::NONE));
        }
        FileKind::Material => {
            painter.circle_stroke(at(8.0, 8.0), 6.0 * scale, stroke);
            painter.circle_filled(at(6.0, 6.0), 1.8 * scale, color);
        }
        FileKind::Script | FileKind::Shader => {
            line(&[(5.5, 4.0), (1.8, 8.0), (5.5, 12.0)]);
            line(&[(10.5, 4.0), (14.2, 8.0), (10.5, 12.0)]);
            if kind == FileKind::Script {
                line(&[(9.2, 3.0), (6.8, 13.0)]);
            } else {
                painter.circle_filled(at(8.0, 8.0), 1.6 * scale, color);
            }
        }
        FileKind::Font => {
            painter.text(rect.center(), Align2::CENTER_CENTER, "A", FontId::proportional(15.0 * scale), color);
        }
        FileKind::Settings => {
            painter.circle_stroke(at(8.0, 8.0), 2.2 * scale, stroke);
            painter.circle_stroke(at(8.0, 8.0), 5.0 * scale, stroke);
            for step in 0..8 {
                let (sin, cos) = (step as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                line(&[(8.0 + cos * 5.0, 8.0 + sin * 5.0), (8.0 + cos * 7.0, 8.0 + sin * 7.0)]);
            }
        }
        FileKind::Asset | FileKind::Text | FileKind::Assembly | FileKind::Project => {
            outline(&[(3.0, 1.5), (9.5, 1.5), (13.0, 5.0), (13.0, 14.5), (3.0, 14.5)]);
            let thin = Stroke::new(1.1 * scale, palette.muted);
            for y in [7.0, 9.5, 12.0] {
                painter.line_segment([at(5.3, y), at(10.7, y)], thin);
            }
        }
    }
}

/// The symbol for starting or stopping playback.
pub fn play(painter: &Painter, center: Pos2, is_playing: bool, size: f32, color: Color32) {
    if is_playing {
        for x in [-0.6, 0.2] {
            painter.rect_filled(Rect::from_min_size(center + vec2(x * size, -size * 0.75), vec2(size * 0.4, size * 1.5)), 1.0, color);
        }
    } else {
        let points = vec![pos2(-0.5, -0.8), pos2(0.85, 0.0), pos2(-0.5, 0.8)];
        let points = points.into_iter().map(|p| center + p.to_vec2() * size).collect();
        painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Symbol {
    Close,
    Up,
    Down,
    CloseFolders,
    Sun,
    Moon,
    Gear,
    Filter,
}

/// A button with a symbol instead of a text.
pub fn button(ui: &mut Ui, symbol: Symbol, hint: &str) -> Response {
    toggle_button(ui, symbol, hint, None)
}

/// A button with a symbol which has another color while something is turned on.
pub fn toggle_button(ui: &mut Ui, symbol: Symbol, hint: &str, active: Option<Color32>) -> Response {
    let height = ui.spacing().interact_size.y;
    let (rect, response) = ui.allocate_exact_size(vec2(height, height), Sense::click());
    let visuals = ui.style().interact(&response);
    ui.painter().rect(rect, visuals.corner_radius, visuals.weak_bg_fill, visuals.bg_stroke, StrokeKind::Inside);
    let (painter, center, color) = (ui.painter(), rect.center(), active.unwrap_or(visuals.fg_stroke.color));
    let stroke = Stroke::new(1.5, color);
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(points.iter().map(|&(x, y)| center + vec2(x, y)).collect(), stroke));
    };
    match symbol {
        Symbol::Close => {
            line(&[(-4.0, -4.0), (4.0, 4.0)]);
            line(&[(-4.0, 4.0), (4.0, -4.0)]);
        }
        Symbol::Up => line(&[(-4.0, 2.0), (0.0, -2.0), (4.0, 2.0)]),
        Symbol::Down => line(&[(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)]),
        Symbol::CloseFolders => {
            painter.rect_stroke(Rect::from_center_size(center, vec2(11.0, 11.0)), 2.0, stroke, StrokeKind::Middle);
            line(&[(-3.0, 0.0), (3.0, 0.0)]);
        }
        Symbol::Sun => {
            painter.circle_stroke(center, 3.2, stroke);
            for step in 0..8 {
                let (sin, cos) = (step as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                line(&[(cos * 5.2, sin * 5.2), (cos * 7.2, sin * 7.2)]);
            }
        }
        Symbol::Filter => {
            line(&[(-5.5, -5.0), (5.5, -5.0), (1.5, 0.5), (1.5, 5.5), (-1.5, 4.0), (-1.5, 0.5), (-5.5, -5.0), (5.5, -5.0)]);
        }
        Symbol::Gear => {
            painter.circle_stroke(center, 2.2, stroke);
            painter.circle_stroke(center, 5.0, stroke);
            for step in 0..8 {
                let (sin, cos) = (step as f32 * std::f32::consts::FRAC_PI_4 + 0.39).sin_cos();
                line(&[(cos * 5.0, sin * 5.0), (cos * 7.2, sin * 7.2)]);
            }
        }
        Symbol::Moon => {
            // The outer edge is a part of a circle, and the inner one a part of a circle beside it.
            let arc = |x: f32, radius: f32, from: f32, to: f32| {
                (0..=16).map(move |i| from + (to - from) * i as f32 / 16.0).map(move |a: f32| (x + a.cos() * radius, a.sin() * radius))
            };
            // The ends are so sharp that one closed line would have long spikes there.
            for points in [arc(0.0, 6.0, -1.1, -5.18).collect::<Vec<_>>(), arc(4.2, 5.55, 1.837, 4.446).collect()] {
                line(&points);
            }
        }
    }
    response.widget_info(|| eframe::egui::WidgetInfo::labeled(eframe::egui::Role::Button, ui.is_enabled(), hint));
    if hint.is_empty() { response } else { response.on_hover_text(hint) }
}

/// The two parts of the window which can be at its left side
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Files,
    Search,
}

/// A large symbol at the left edge of the window, which opens one of the parts beside it
pub fn activity(ui: &mut Ui, activity: Activity, hint: &str, is_active: bool, palette: &Palette) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, width), Sense::click());
    let (painter, center) = (ui.painter(), rect.center());
    if is_active {
        painter.rect_filled(Rect::from_min_size(rect.min, vec2(2.5, rect.height())), 0.0, palette.accent);
    }
    let stroke = Stroke::new(1.6, if is_active || response.hovered() { palette.strong } else { palette.muted });
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(points.iter().map(|&(x, y)| center + vec2(x, y)).collect(), stroke));
    };
    match activity {
        Activity::Files => {
            painter.rect_stroke(Rect::from_min_max(center + vec2(-9.0, -4.0), center + vec2(3.0, 10.0)), 1.5, stroke, StrokeKind::Middle);
            line(&[(-4.0, -4.0), (-4.0, -10.0), (4.5, -10.0), (9.0, -5.5), (9.0, 5.0), (3.0, 5.0)]);
            line(&[(4.5, -10.0), (4.5, -5.5), (9.0, -5.5)]);
        }
        Activity::Search => {
            painter.circle_stroke(center + vec2(2.0, -2.0), 6.8, stroke);
            line(&[(-3.0, 3.0), (-9.0, 9.0)]);
        }
    }
    response.widget_info(|| eframe::egui::WidgetInfo::labeled(eframe::egui::Role::Button, ui.is_enabled(), hint));
    response.on_hover_text(hint)
}

/// The logo, which `tools/logo.py` draws
pub fn logo_pixels() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/logo.png")).expect("the logo is a valid image")
}

/// Shows the logo as a square.
pub fn logo(ui: &mut egui::Ui, size: f32) -> egui::Response {
    let id = egui::Id::unique("logo");
    let texture = ui.data(|data| data.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let pixels = logo_pixels();
        let image = egui::ColorImage::from_rgba_unmultiplied([pixels.width as usize, pixels.height as usize], &pixels.rgba);
        // Without smaller copies of the picture, the edges are not smooth in the top bar.
        let options = egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR };
        let texture = ui.ctx().load_texture("logo", image, options);
        ui.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    ui.add(egui::Image::new((texture.id(), egui::Vec2::splat(size))).alt_text("RustRipper"))
}
