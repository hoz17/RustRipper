//! The colors and fonts of the window.

use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Theme};

/// Colors with names which tell what they are used for.
pub struct Palette {
    pub background: Color32,
    pub panel: Color32,
    pub border: Color32,
    pub text: Color32,
    pub strong: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub selection: Color32,
    pub hover: Color32,
    pub folder: Color32,
    pub error: Color32,
    pub match_background: Color32,
    pub code: CodeColors,
}

pub struct CodeColors {
    pub keyword: Color32,
    pub type_name: Color32,
    pub string: Color32,
    pub number: Color32,
    pub comment: Color32,
    pub function: Color32,
    pub key: Color32,
}

const fn color(value: u32) -> Color32 {
    Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

pub static DARK: Palette = Palette {
    background: color(0x0D1117),
    panel: color(0x151B23),
    border: color(0x2A313C),
    text: color(0xD1D7E0),
    strong: color(0xF0F6FC),
    muted: color(0x9198A1),
    accent: color(0x4493F8),
    selection: color(0x1F2D42),
    hover: color(0x1C232D),
    folder: color(0x7D8FA8),
    error: color(0xF85149),
    match_background: color(0x5A4A12),
    code: CodeColors {
        keyword: color(0xFF7B72),
        type_name: color(0xFFA657),
        string: color(0xA5D6FF),
        number: color(0x79C0FF),
        comment: color(0x8B949E),
        function: color(0xD2A8FF),
        key: color(0x7EE787),
    },
};

pub static LIGHT: Palette = Palette {
    background: color(0xFFFFFF),
    panel: color(0xF6F8FA),
    border: color(0xD1D9E0),
    text: color(0x25292E),
    strong: color(0x010409),
    muted: color(0x59636E),
    accent: color(0x0969DA),
    selection: color(0xDDEBFB),
    hover: color(0xEAEEF2),
    folder: color(0x54AEFF),
    error: color(0xCF222E),
    match_background: color(0xFFF1B0),
    code: CodeColors {
        keyword: color(0xCF222E),
        type_name: color(0x953800),
        string: color(0x0A3069),
        number: color(0x0550AE),
        comment: color(0x6E7781),
        function: color(0x8250DF),
        key: color(0x116329),
    },
};

pub fn palette(ctx: &egui::Context) -> &'static Palette {
    if ctx.theme() == Theme::Dark { &DARK } else { &LIGHT }
}

/// Uses the fonts of the system if they exist, because they have the letters of many languages.
pub fn set_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let (folder, files) = if cfg!(windows) {
        (windows, ["segoeui.ttf", "consola.ttf"])
    } else if cfg!(target_os = "macos") {
        ("/System/Library/Fonts".into(), ["SFNS.ttf", "SFNSMono.ttf"])
    } else {
        ("/usr/share/fonts/truetype/dejavu".into(), ["DejaVuSans.ttf", "DejaVuSansMono.ttf"])
    };
    for (file, family) in files.into_iter().zip([FontFamily::Proportional, FontFamily::Monospace]) {
        if let Ok(data) = std::fs::read(folder.join(file)) {
            fonts.font_data.insert(file.to_owned(), Arc::new(FontData::from_owned(data)));
            fonts.families.entry(family).or_default().insert(0, file.to_owned());
        }
    }
    ctx.set_fonts(fonts);
}

pub fn set_styles(ctx: &egui::Context) {
    for (theme, palette) in [(Theme::Dark, &DARK), (Theme::Light, &LIGHT)] {
        ctx.style_mut_of(theme, |style| {
            for (name, size) in [(TextStyle::Body, 13.5), (TextStyle::Button, 13.5), (TextStyle::Small, 11.5), (TextStyle::Heading, 19.0)] {
                style.text_styles.insert(name, FontId::proportional(size));
            }
            style.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
            style.spacing.button_padding = egui::vec2(10.0, 5.0);
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.interact_size.y = 26.0;
            style.interaction.tooltip_delay = 0.4;
            let visuals = &mut style.visuals;
            visuals.panel_fill = palette.background;
            visuals.window_fill = palette.panel;
            visuals.extreme_bg_color = palette.background;
            visuals.faint_bg_color = palette.panel;
            visuals.window_stroke = Stroke::new(1.0, palette.border);
            visuals.hyperlink_color = palette.accent;
            visuals.selection.bg_fill = palette.accent.gamma_multiply(0.4);
            visuals.selection.stroke = Stroke::new(1.0, palette.accent);
            visuals.slider_trailing_fill = true;
            let widgets = &mut visuals.widgets;
            widgets.noninteractive.bg_stroke = Stroke::new(1.0, palette.border);
            widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text);
            for (widget, fill, border) in [
                (&mut widgets.inactive, palette.panel, palette.border),
                (&mut widgets.hovered, palette.hover, palette.muted),
                (&mut widgets.active, palette.selection, palette.accent),
                (&mut widgets.open, palette.hover, palette.border),
            ] {
                widget.weak_bg_fill = fill;
                widget.bg_fill = fill;
                widget.bg_stroke = Stroke::new(1.0, border);
                widget.fg_stroke = Stroke::new(1.0, palette.text);
                widget.corner_radius = CornerRadius::same(6);
                widget.expansion = 0.0;
            }
            // This is the line of sliders, which would have the color of the windows otherwise.
            widgets.inactive.bg_fill = palette.border;
        });
    }
}
