//! Plays sounds and shows their shape.

use std::io::Cursor;
use std::time::Duration;

use eframe::egui::{self, Sense, Slider, Stroke, Ui, pos2, vec2};
use ripper_core::io::Bytes;
use rodio::{Decoder, MixerDeviceSink, Player, Source};

use crate::icons;
use crate::language::{Words, duration, size};
use crate::preferences::ViewOptions;
use crate::theme::Palette;
use crate::viewer::takes_keys;

/// The device for playing sounds, which is opened when it is needed first.
#[derive(Default)]
pub struct Speaker {
    sink: Option<MixerDeviceSink>,
}

impl Speaker {
    pub fn player(&mut self, volume: f32) -> Result<Player, String> {
        if self.sink.is_none() {
            let mut sink = rodio::DeviceSinkBuilder::open_default_sink().map_err(|e| e.to_string())?;
            sink.log_on_drop(false);
            self.sink = Some(sink);
        }
        let sink = self.sink.as_ref().ok_or("no device")?;
        let player = Player::connect_new(sink.mixer());
        player.set_volume(volume);
        Ok(player)
    }
}

/// A sound which is ready to be played.
pub struct SoundInfo {
    pub data: Bytes,
    pub extension: String,
    channels: u16,
    rate: u32,
    seconds: f32,
    /// The lowest and highest values in equal parts of the sound.
    shape: Vec<(f32, f32)>,
}

const SHAPE_PARTS: usize = 1200;

impl SoundInfo {
    pub fn read(data: Bytes, extension: &str) -> Result<Self, String> {
        let decoder = Decoder::try_from(Cursor::new(data.clone())).map_err(|e| e.to_string())?;
        let (channels, rate) = (decoder.channels().get(), decoder.sample_rate().get());
        let samples: Vec<f32> = decoder.collect();
        let shape = samples
            .chunks(samples.len().div_ceil(SHAPE_PARTS).max(1))
            .map(|part| part.iter().fold((0.0f32, 0.0f32), |(min, max), &s| (min.min(s), max.max(s))))
            .collect();
        let seconds = samples.len() as f32 / f32::from(channels) / rate as f32;
        Ok(Self { data, extension: extension.to_owned(), channels, rate, seconds, shape })
    }
}

pub struct AudioView {
    info: SoundInfo,
    player: Option<Player>,
    /// Whether the sound was never shown
    is_new: bool,
    volume: f32,
    error: Option<String>,
}

impl AudioView {
    pub fn new(info: SoundInfo) -> Self {
        Self { info, player: None, is_new: true, volume: 0.0, error: None }
    }

    fn start(&mut self, speaker: &mut Speaker, at: f32) {
        let result = Decoder::try_from(Cursor::new(self.info.data.clone())).map_err(|e| e.to_string()).and_then(|decoder| {
            let player = speaker.player(self.volume)?;
            player.append(decoder);
            if at > 0.0 {
                player.try_seek(Duration::from_secs_f32(at)).map_err(|e| e.to_string())?;
            }
            Ok(player)
        });
        match result {
            Ok(player) => (self.player, self.error) = (Some(player), None),
            Err(error) => self.error = Some(error),
        }
    }

    pub fn toggle(&mut self, speaker: &mut Speaker) {
        match &self.player {
            Some(player) if !player.empty() => {
                if player.is_paused() {
                    player.play();
                } else {
                    player.pause();
                }
            }
            _ => self.start(speaker, 0.0),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, palette: &Palette, words: Words, options: &mut ViewOptions, speaker: &mut Speaker) {
        self.volume = options.volume;
        if let Some(player) = &self.player {
            player.set_volume(self.volume);
        }
        let is_first = std::mem::take(&mut self.is_new);
        if is_first && options.starts_playing || options.repeats && self.player.as_ref().is_some_and(Player::empty) {
            self.start(speaker, 0.0);
        }
        let is_playing = self.player.as_ref().is_some_and(|p| !p.empty() && !p.is_paused());
        let position = self.player.as_ref().filter(|p| !p.empty()).map_or(0.0, |p| p.get_pos().as_secs_f32().min(self.info.seconds));
        if is_playing {
            ui.ctx().request_repaint_after_secs(1.0 / 30.0);
        }
        if takes_keys(ui) && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
            self.toggle(speaker);
        }
        ui.add_space(8.0);
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 180.0), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 8.0, palette.panel);
        let inner = rect.shrink2(vec2(12.0, 14.0));
        let progress = position / self.info.seconds.max(1e-3);
        let count = self.info.shape.len().max(1) as f32;
        for (index, &(low, high)) in self.info.shape.iter().enumerate() {
            let part = index as f32 / count;
            let x = inner.left() + part * inner.width();
            let y = |value: f32| inner.center().y - value.clamp(-1.0, 1.0) * inner.height() / 2.0;
            let color = if part < progress { palette.accent } else { palette.muted.gamma_multiply(0.7) };
            painter.line_segment([pos2(x, y(high) - 0.5), pos2(x, y(low) + 0.5)], Stroke::new((inner.width() / count).max(1.0), color));
        }
        let x = inner.left() + progress * inner.width();
        painter.line_segment([pos2(x, rect.top() + 6.0), pos2(x, rect.bottom() - 6.0)], Stroke::new(1.5, palette.strong));
        if let (true, Some(pointer)) = (response.clicked() || response.drag_stopped(), response.interact_pointer_pos()) {
            let target = ((pointer.x - inner.left()) / inner.width()).clamp(0.0, 0.999) * self.info.seconds;
            self.start(speaker, target);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let (rect, response) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::click());
            ui.painter().circle_filled(
                rect.center(),
                20.0,
                if response.hovered() { palette.accent.gamma_multiply(0.85) } else { palette.accent },
            );
            icons::play(ui.painter(), rect.center(), is_playing, 9.0, egui::Color32::WHITE);
            if response.clicked() {
                self.toggle(speaker);
            }
            ui.add_space(6.0);
            ui.label(format!("{} / {}", duration(position), duration(self.info.seconds)));
            ui.separator();
            ui.checkbox(&mut options.repeats, words.pick("Repeat", "Lặp lại"));
            ui.separator();
            ui.label(words.pick("Volume", "Âm lượng"));
            ui.add(Slider::new(&mut options.volume, 0.0..=1.0).show_value(false));
        });
        ui.add_space(6.0);
        let channels = match self.info.channels {
            1 => words.pick("mono", "một kênh").to_owned(),
            2 => words.pick("stereo", "hai kênh").to_owned(),
            count => format!("{count} {}", words.pick("channels", "kênh")),
        };
        ui.weak(format!("{} · {} Hz · {channels} · {}", self.info.extension.to_uppercase(), self.info.rate, size(self.info.data.len())));
        if let Some(error) = &self.error {
            ui.colored_label(palette.error, error);
        }
    }
}
