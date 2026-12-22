use crate::{Options, Session, LICENSES};
use alhazen_core::{PlayerState, VideoFrame};
use anyhow::{Context, Result};
use eframe::{
    egui::{self, Key},
    glow::{self, HasContext},
};
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

struct Display {
    handle: glow::Texture,
    id: egui::TextureId,
}

impl Display {
    fn new(frame: &mut eframe::Frame) -> Result<Self> {
        let gl = frame.gl().context("OpenGL unavailable")?;
        // SAFETY: eframe owns the current GL context and the registered texture.
        let handle = unsafe { gl.create_texture() }.map_err(anyhow::Error::msg)?;
        Ok(Self {
            handle,
            id: frame.register_native_glow_texture(handle),
        })
    }
    fn upload(&self, gl: &glow::Context, frame: &VideoFrame) -> Result<()> {
        let VideoFrame::Bgra {
            width,
            height,
            bgra,
            ..
        } = frame
        else {
            anyhow::bail!("Expected BGRA output")
        };
        anyhow::ensure!(
            bgra.len() == *width as usize * *height as usize * 4,
            "Invalid frame size"
        );
        // SAFETY: Alhazen provides four bytes per pixel without row padding.
        // The caller runs on the GL thread. Restore the binding after each upload.
        unsafe {
            let old = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.handle));
            for key in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, key, glow::LINEAR as i32);
            }
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                *width as i32,
                *height as i32,
                0,
                glow::BGRA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(bgra)),
            );
            gl.bind_texture(glow::TEXTURE_2D, old);
        }
        Ok(())
    }
}

fn save(path: PathBuf, frame: VideoFrame) -> Result<String> {
    let VideoFrame::Bgra {
        width,
        height,
        bgra,
        pts,
    } = frame
    else {
        anyhow::bail!("No BGRA frame")
    };
    let file = path.with_extension(format!("alhazen-{}ms.png", pts.as_millis()));
    let mut pixels = bgra.to_vec();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(std::fs::File::create_new(&file)?),
        width,
        height,
    );
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    writer.finish()?;
    Ok(format!("Saved {}", file.display()))
}

fn time(seconds: f64) -> String {
    let ms = (seconds * 1000.).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

#[derive(Default)]
struct App {
    opts: Options,
    path: Option<PathBuf>,
    session: Option<Session>,
    loading: Option<mpsc::Receiver<Result<Session>>>,
    saving: Option<mpsc::Receiver<Result<String>>>,
    message: String,
    texture: Option<Display>,
    window: Option<(u32, u32)>,
    licenses: bool,
}

impl App {
    fn open(&mut self, path: PathBuf, ctx: &egui::Context) {
        if let Some(old) = self.session.take() {
            old.player.pause();
            std::thread::spawn(move || drop(old));
        }
        self.path = Some(path.clone());
        self.message = "Opening…".into();
        let config = self.opts.config(self.window);
        let (tx, rx) = mpsc::channel();
        self.loading = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Session::open(path, config));
            ctx.request_repaint();
        });
    }
    fn refresh(&mut self, frame: &mut eframe::Frame) -> Result<()> {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(result) => {
                    self.loading = None;
                    let session = result?;
                    session
                        .player
                        .set_max_output_size(self.opts.size(self.window));
                    session.player.play();
                    self.session = Some(session);
                    self.message.clear();
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.loading = None;
                    anyhow::bail!("Player stopped during open");
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if let Some(rx) = &self.saving {
            match rx.try_recv() {
                Ok(result) => {
                    self.message = result.unwrap_or_else(|e| format!("PNG export failed: {e}"));
                    self.saving = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.saving = None;
                    self.message = "PNG export stopped".into();
                }
                Err(mpsc::TryRecvError::Empty) => (),
            }
        }
        if let Some(s) = &mut self.session {
            if s.tick()? {
                let t = Instant::now();
                if self.texture.is_none() {
                    self.texture = Some(Display::new(frame)?);
                }
                self.texture.as_ref().unwrap().upload(
                    frame.gl().context("OpenGL unavailable")?,
                    s.frame.as_ref().unwrap(),
                )?;
                s.upload_ms = t.elapsed().as_secs_f64() * 1000.;
            }
        }
        Ok(())
    }
    fn controls(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(s) = &mut self.session else { return };
        let key = |key| !ctx.wants_keyboard_input() && ctx.input(|i| i.key_pressed(key));
        let duration = s.player.duration().unwrap_or_default().as_secs_f64();
        let mut pos = s.player.position().as_secs_f64();
        ui.horizontal(|ui| {
            ui.monospace(time(pos));
            ui.spacing_mut().slider_width = (ui.available_width() - 110.).max(40.);
            let slider = egui::Slider::new(&mut pos, 0.0..=duration)
                .show_value(false)
                .smart_aim(false);
            if ui
                .add_enabled(duration > 0. && s.player.is_seekable(), slider)
                .changed()
            {
                s.seek(pos);
            }
            ui.monospace(time(duration));
        });
        ui.horizontal_wrapped(|ui| {
            let title = match s.player.state() {
                PlayerState::Playing | PlayerState::Buffering => "Pause",
                PlayerState::Ended => "Replay",
                _ => "Play",
            };
            if ui.button(title).clicked() || key(Key::Space) {
                s.toggle();
            }
            for (title, k, step) in [("−5 s", Key::ArrowLeft, -5.), ("+5 s", Key::ArrowRight, 5.)]
            {
                if ui.button(title).clicked() || key(k) {
                    s.seek(pos + step);
                }
            }
            let muted = s.player.is_muted();
            if ui.button(if muted { "Unmute" } else { "Mute" }).clicked() || key(Key::M) {
                s.player.set_muted(!muted);
            }
            let mut volume = s.player.volume();
            if ui
                .add(egui::Slider::new(&mut volume, 0.0..=1.0).text("Volume"))
                .changed()
            {
                s.player.set_volume(volume);
            }
            let mut speed = s.player.speed();
            egui::ComboBox::from_id_salt("speed")
                .selected_text(format!("{speed}×"))
                .show_ui(ui, |ui| {
                    for rate in [0.5, 0.75, 1., 1.25, 1.5, 2.] {
                        ui.selectable_value(&mut speed, rate, format!("{rate}×"));
                    }
                });
            if speed != s.player.speed() {
                s.player.set_speed(speed);
            }
            if ui
                .add_enabled(
                    s.frame.is_some() && self.saving.is_none(),
                    egui::Button::new("Save PNG"),
                )
                .clicked()
            {
                let frame = s.frame.clone().unwrap();
                let path = self.path.clone().unwrap();
                let (tx, rx) = mpsc::channel();
                self.saving = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(save(path, frame));
                });
            }
            if ui.button("Copy report").clicked() {
                ctx.copy_text(format!(
                    "{}\n{:?} at {} / {} · {}×\n{}",
                    s.report(),
                    s.player.state(),
                    time(pos),
                    time(duration),
                    speed,
                    s.warnings.iter().cloned().collect::<Vec<_>>().join("\n")
                ));
            }
        });
        if let Some(w) = s.warnings.back() {
            ui.colored_label(egui::Color32::LIGHT_YELLOW, w);
        }
    }
}

#[test]
fn timestamps() {
    assert_eq!(time(3661.125), "01:01:01.125");
    assert_eq!(time(59.9999), "00:01:00.000");
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(path) = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone())) {
            self.open(path, ctx);
        }
        if let Err(e) = self.refresh(frame) {
            self.message = format!("{e:#}");
            self.session = None;
        }
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(5.);
            ui.horizontal(|ui| {
                ui.heading("Alhazen");
                ui.checkbox(&mut self.opts.stats, "Stats");
                if ui.button("Licenses").clicked() {
                    self.licenses = true;
                }
                if let Some(s) = &self.session {
                    ui.label(format!(
                        "{:?} · {}",
                        s.player.state(),
                        s.player.stats().video_backend.unwrap_or("pending")
                    ));
                }
                if let Some(path) = &self.path {
                    ui.add(
                        egui::Label::new(path.file_name().unwrap_or_default().to_string_lossy())
                            .truncate(),
                    );
                }
            });
            if self.opts.stats {
                if let Some(s) = &self.session {
                    ui.monospace(s.report());
                }
            }
            ui.add_space(5.);
        });
        egui::TopBottomPanel::bottom("controls").show(ctx, |ui| {
            ui.add_space(6.);
            self.controls(ctx, ui);
            if !self.message.is_empty() {
                ui.label(&self.message);
            }
            ui.add_space(6.);
        });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::from_rgb(13, 16, 21)))
            .show(ctx, |ui| {
                let size = ui.available_size() * ctx.pixels_per_point();
                let window = Some(((size.x as u32).max(2), (size.y as u32).max(2)));
                if window != self.window {
                    self.window = window;
                    if let Some(s) = &self.session {
                        s.player.set_max_output_size(self.opts.size(window));
                    }
                }
                ui.centered_and_justified(|ui| {
                    if let (Some(t), Some(p)) = (
                        &self.texture,
                        self.session.as_ref().and_then(|s| s.frame.as_ref()),
                    ) {
                        let (w, h) = p.size();
                        let size = egui::vec2(w as f32, h as f32);
                        let scale = (ui.available_size() / size).min_elem();
                        ui.image((t.id, size * scale));
                    } else if self.loading.is_some() || self.session.is_some() {
                        ui.spinner();
                    } else {
                        ui.heading("Drop an MP4 or MKV video here");
                    }
                });
            });
        egui::Window::new("Licenses")
            .open(&mut self.licenses)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.label(LICENSES);
            });
        if let Some(s) = &self.session {
            if matches!(
                s.player.state(),
                PlayerState::Playing | PlayerState::Buffering | PlayerState::Loading
            ) || s.seeking.is_some()
            {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else if self.loading.is_some() || self.saving.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

pub fn run(opts: Options, path: Option<PathBuf>) -> Result<()> {
    let window = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1060., 720.])
            .with_min_inner_size([540., 420.]),
        ..Default::default()
    };
    eframe::run_native(
        "Pichouse · Alhazen test",
        window,
        Box::new(move |cc| {
            let mut app = App {
                opts,
                window: Some((1060, 720)),
                ..Default::default()
            };
            if let Some(p) = path {
                app.open(p, &cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}
