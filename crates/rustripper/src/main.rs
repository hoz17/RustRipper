//! Opens the window. Paths of games can be given as arguments.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adb;
mod app;
mod device_window;
mod download;
mod export_window;
mod highlight;
mod icons;
mod language;
mod preferences;
mod remote_window;
#[cfg(feature = "screenshots")]
mod screenshots;
mod search;
mod search_panel;
mod settings_window;
mod theme;
mod tree;
mod update;
#[cfg(windows)]
mod video_reader;
mod viewer;

fn main() -> eframe::Result {
    let paths = std::env::args_os().skip(1).map(Into::into).collect();
    let viewport = eframe::egui::ViewportBuilder::default().with_inner_size([1360.0, 860.0]).with_min_inner_size([760.0, 480.0]);
    let options = eframe::NativeOptions {
        viewport: viewport.with_icon(icons::logo_pixels()),
        depth_buffer: 24,
        multisampling: 4,
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "RustRipper",
        options,
        Box::new(|context| {
            let app = app::App::new(&context.egui_ctx, paths);
            #[cfg(feature = "screenshots")]
            let app = screenshots::Photographer::new(app);
            Ok(Box::new(app))
        }),
    )
}
