//! Plays videos. Pictures and sound are decoded in other threads.

use eframe::egui::Ui;
use ripper_core::io::Bytes;

use super::audio::Speaker;
use crate::language::{Words, size};
use crate::preferences::ViewOptions;
use crate::theme::Palette;

pub struct VideoView {
    data: Bytes,
    extension: String,
    #[cfg(windows)]
    player: player::VideoPlayer,
}

impl VideoView {
    pub fn new(data: Bytes, extension: &str) -> Self {
        Self {
            #[cfg(windows)]
            player: player::VideoPlayer::new(data.clone(), extension),
            data,
            extension: extension.to_owned(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, palette: &Palette, words: Words, options: &mut ViewOptions, speaker: &mut Speaker) {
        #[cfg(windows)]
        self.player.show(ui, palette, words, options, speaker);
        #[cfg(not(windows))]
        {
            let _ = (palette, options, speaker);
            ui.label(words.pick(
                "Videos can only be played on Windows. Export the file to see it.",
                "Chỉ phát được video trên Windows. Hãy xuất file để xem.",
            ));
        }
        ui.weak(format!("{} · {}", self.extension.to_uppercase(), size(self.data.len())));
    }
}

#[cfg(windows)]
mod player {
    use std::collections::VecDeque;
    use std::num::NonZero;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
    use std::time::{Duration, Instant};

    use eframe::egui::{self, Color32, ColorImage, Rect, Sense, Slider, TextureHandle, TextureOptions, Ui, pos2, vec2};
    use ripper_core::io::Bytes;
    use rodio::{Player, Source};

    use super::Speaker;
    use crate::icons;
    use crate::language::{Words, duration};
    use crate::preferences::ViewOptions;
    use crate::theme::Palette;
    use crate::video_reader::{self, Frame, VideoReader};
    use crate::viewer::takes_keys;

    enum Message {
        Start { length: Duration, size: [usize; 2] },
        Frame(Frame),
        Sound(SoundStream),
        Error(String),
    }

    pub struct VideoPlayer {
        data: Bytes,
        extension: String,
        length: Duration,
        size: [usize; 2],
        messages: Option<Receiver<Message>>,
        waiting: VecDeque<Frame>,
        texture: Option<TextureHandle>,
        player: Option<Player>,
        /// The time in the video when it was started or stopped, and when it was started.
        position: Duration,
        started: Option<Instant>,
        is_finished: bool,
        /// The first picture is shown without playing.
        needs_picture: bool,
        error: Option<String>,
        stop: Arc<AtomicBool>,
    }

    impl VideoPlayer {
        pub fn new(data: Bytes, extension: &str) -> Self {
            Self {
                data,
                extension: extension.to_owned(),
                length: Duration::ZERO,
                size: [16, 9],
                messages: None,
                waiting: VecDeque::new(),
                texture: None,
                player: None,
                position: Duration::ZERO,
                started: None,
                is_finished: false,
                needs_picture: true,
                error: None,
                stop: Arc::default(),
            }
        }

        /// The current time in the video.
        fn time(&self) -> Duration {
            let time = self.position + self.started.map_or(Duration::ZERO, |s| s.elapsed());
            if self.length > Duration::ZERO { time.min(self.length) } else { time }
        }

        /// Starts to decode at a time.
        fn load(&mut self, ctx: &egui::Context, at: Duration) {
            self.stop.store(true, Ordering::Relaxed);
            self.stop = Arc::default();
            self.waiting.clear();
            self.player = None;
            (self.is_finished, self.needs_picture, self.error) = (false, true, None);
            self.position = at;
            let (sender, receiver) = sync_channel(6);
            self.messages = Some(receiver);
            for is_sound in [false, true] {
                let (data, extension, sender, stop, ctx) =
                    (self.data.clone(), self.extension.clone(), sender.clone(), self.stop.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let result = if is_sound {
                        send_sound(&data, &extension, at, &sender, &stop)
                    } else {
                        send_pictures(&data, &extension, at, &sender, &stop, &ctx)
                    };
                    // Many videos have no sound.
                    if let (Err(error), false) = (result, is_sound) {
                        let _ = sender.send(Message::Error(error.message()));
                    }
                    ctx.request_repaint();
                });
            }
        }

        fn play(&mut self) {
            self.started = Some(Instant::now());
            if let Some(player) = &self.player {
                player.play();
            }
        }

        fn pause(&mut self) {
            self.position = self.time();
            self.started = None;
            if let Some(player) = &self.player {
                player.pause();
            }
        }

        fn receive(&mut self, ui: &Ui, options: &ViewOptions, speaker: &mut Speaker) {
            while self.waiting.len() < 6
                && let Some(messages) = &self.messages
            {
                match messages.try_recv() {
                    Ok(Message::Start { length, size }) => (self.length, self.size) = (length, size),
                    Ok(Message::Frame(frame)) => self.waiting.push_back(frame),
                    Ok(Message::Sound(stream)) => {
                        if let Ok(player) = speaker.player(options.volume) {
                            if self.started.is_none() {
                                player.pause();
                            }
                            player.append(stream);
                            self.player = Some(player);
                        }
                    }
                    Ok(Message::Error(error)) => self.error = Some(error),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.is_finished = true;
                        self.messages = None;
                    }
                }
            }
            let time = self.time();
            let mut shown = None;
            while self.waiting.front().is_some_and(|f| f.time <= time || self.needs_picture) {
                shown = self.waiting.pop_front();
                self.needs_picture = false;
            }
            if let Some(frame) = shown {
                let image = ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &frame.pixels);
                match &mut self.texture {
                    Some(texture) => texture.set(image, TextureOptions::LINEAR),
                    None => self.texture = Some(ui.ctx().load_texture("video", image, TextureOptions::LINEAR)),
                }
            }
            if self.is_finished && self.waiting.is_empty() && self.started.is_some() && time >= self.length {
                self.pause();
                if options.repeats {
                    self.toggle(ui.ctx());
                }
            }
        }

        fn toggle(&mut self, ctx: &egui::Context) {
            if self.started.is_some() {
                self.pause();
            } else {
                if self.time() + Duration::from_millis(50) >= self.length && self.length > Duration::ZERO {
                    self.load(ctx, Duration::ZERO);
                }
                self.play();
            }
        }

        pub fn show(&mut self, ui: &mut Ui, palette: &Palette, words: Words, options: &mut ViewOptions, speaker: &mut Speaker) {
            if self.texture.is_none() && self.messages.is_none() && self.error.is_none() && !self.is_finished {
                self.load(ui.ctx(), Duration::ZERO);
                if options.starts_playing {
                    self.play();
                }
            }
            if let Some(player) = &self.player {
                player.set_volume(options.volume);
            }
            self.receive(ui, options, speaker);
            if takes_keys(ui) && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space)) {
                self.toggle(ui.ctx());
            }
            let (rect, response) = ui.allocate_exact_size(ui.available_size() - vec2(0.0, 84.0), Sense::click());
            ui.painter().rect_filled(rect, 6.0, Color32::BLACK);
            if response.clicked() {
                self.toggle(ui.ctx());
            }
            if let Some(error) = &self.error {
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, error, egui::FontId::proportional(14.0), Color32::LIGHT_RED);
            } else if let Some(texture) = &self.texture {
                let size = vec2(self.size[0] as f32, self.size[1] as f32);
                let scale = (rect.width() / size.x).min(rect.height() / size.y);
                ui.painter().image(
                    texture.id(),
                    Rect::from_center_size(rect.center(), size * scale),
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            self.show_controls(ui, palette, words, options);
            if self.started.is_some() || self.needs_picture && self.error.is_none() {
                ui.ctx().request_repaint_after_secs(1.0 / 60.0);
            }
        }

        fn show_controls(&mut self, ui: &mut Ui, palette: &Palette, words: Words, options: &mut ViewOptions) {
            ui.horizontal(|ui| {
                let (rect, response) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
                ui.painter().circle_filled(rect.center(), 18.0, palette.accent);
                icons::play(ui.painter(), rect.center(), self.started.is_some(), 8.0, Color32::WHITE);
                if response.clicked() {
                    self.toggle(ui.ctx());
                }
                let mut time = self.time().as_secs_f32();
                ui.label(format!("{} / {}", duration(time), duration(self.length.as_secs_f32())));
                ui.spacing_mut().slider_width = (ui.available_width() - 310.0).max(80.0);
                let slider = ui.add(Slider::new(&mut time, 0.0..=self.length.as_secs_f32().max(0.01)).show_value(false));
                if slider.drag_stopped() || slider.clicked() {
                    self.load(ui.ctx(), Duration::from_secs_f32(time));
                    if self.started.is_some() {
                        self.play();
                    }
                }
                ui.checkbox(&mut options.repeats, words.pick("Repeat", "Lặp lại"));
                ui.label(words.pick("Volume", "Âm lượng"));
                ui.spacing_mut().slider_width = 90.0;
                ui.add(Slider::new(&mut options.volume, 0.0..=1.0).show_value(false));
            });
            ui.weak(format!("{} × {}", self.size[0], self.size[1]));
        }
    }

    impl Drop for VideoPlayer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn send_pictures(
        data: &Bytes,
        extension: &str,
        at: Duration,
        sender: &SyncSender<Message>,
        stop: &AtomicBool,
        ctx: &egui::Context,
    ) -> windows::core::Result<()> {
        let mut reader = VideoReader::pictures(data, extension)?;
        let _ = sender.send(Message::Start { length: video_reader::duration(&reader), size: reader.size() });
        if at > Duration::ZERO {
            reader.seek(at)?;
        }
        while !stop.load(Ordering::Relaxed)
            && let Some(frame) = reader.next_frame()?
        {
            // Decoding starts at an earlier picture which does not depend on others.
            if frame.time + Duration::from_millis(20) >= at && sender.send(Message::Frame(frame)).is_err() {
                break;
            }
            ctx.request_repaint();
        }
        Ok(())
    }

    fn send_sound(
        data: &Bytes,
        extension: &str,
        at: Duration,
        sender: &SyncSender<Message>,
        stop: &AtomicBool,
    ) -> windows::core::Result<()> {
        let mut reader = VideoReader::sound(data, extension)?;
        if at > Duration::ZERO {
            reader.seek(at)?;
        }
        let (Some(channels), Some(rate)) = (NonZero::new(reader.channels), NonZero::new(reader.rate)) else { return Ok(()) };
        let (parts, receiver) = sync_channel(32);
        let _ = sender.send(Message::Sound(SoundStream { parts: receiver, current: Vec::new().into_iter(), channels, rate }));
        while !stop.load(Ordering::Relaxed)
            && let Some(part) = reader.next_sound()?
        {
            if parts.send(part).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// Sound which arrives while it is played.
    struct SoundStream {
        parts: Receiver<Vec<f32>>,
        current: std::vec::IntoIter<f32>,
        channels: NonZero<u16>,
        rate: NonZero<u32>,
    }

    impl Iterator for SoundStream {
        type Item = f32;

        fn next(&mut self) -> Option<f32> {
            loop {
                if let Some(value) = self.current.next() {
                    return Some(value);
                }
                self.current = self.parts.recv_timeout(Duration::from_secs(2)).ok()?.into_iter();
            }
        }
    }

    impl Source for SoundStream {
        fn current_span_len(&self) -> Option<usize> {
            None
        }

        fn channels(&self) -> NonZero<u16> {
            self.channels
        }

        fn sample_rate(&self) -> NonZero<u32> {
            self.rate
        }

        fn total_duration(&self) -> Option<Duration> {
            None
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use crate::video_reader::VideoReader;

    /// Reads the file in `RUSTRIPPER_VIDEO`, because the repository has no videos.
    #[test]
    fn videos_are_decoded() {
        let Some(path) = std::env::var_os("RUSTRIPPER_VIDEO").map(std::path::PathBuf::from) else { return };
        let extension = path.extension().unwrap_or_default().to_string_lossy().into_owned();
        let data = std::fs::read(&path).unwrap().into();
        let mut reader = VideoReader::pictures(&data, &extension).unwrap();
        let mut count = 0;
        let mut last = std::time::Duration::ZERO;
        while let Some(frame) = reader.next_frame().unwrap() {
            assert_eq!(frame.pixels.len(), frame.width * frame.height * 4);
            (count, last) = (count + 1, frame.time);
        }
        println!("{:?}, {count} pictures until {last:?} of {:?}", reader.size(), crate::video_reader::duration(&reader));
        assert!(count > 0);
        reader.seek(last / 2).unwrap();
        assert!(reader.next_frame().unwrap().unwrap().time <= last / 2 + std::time::Duration::from_millis(50));
        if let Ok(mut sound) = VideoReader::sound(&data, &extension) {
            let mut samples = 0;
            while let Some(part) = sound.next_sound().unwrap() {
                samples += part.len();
            }
            println!(
                "{} channels, {} Hz, {:.2} s",
                sound.channels,
                sound.rate,
                samples as f32 / f32::from(sound.channels) / sound.rate as f32
            );
        }
    }
}
