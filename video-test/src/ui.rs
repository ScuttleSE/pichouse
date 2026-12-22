use crate::{benchmark, ms, oxide, seek, Picture, Settings, Timing};
use anyhow::{Context, Result};
use eframe::{
    egui::{self, Key},
    glow::{self, HasContext},
};
use std::collections::VecDeque;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
enum Action {
    Open,
    Next,
    Seek(f64),
    Bench,
    Save,
}
struct Reply {
    frame: Option<Picture>,
    info: String,
    duration: f64,
    message: String,
}
type Request = (usize, PathBuf, Action);
type Response = (usize, Action, Result<Reply>);

fn worker(
    mode: Settings,
    ctx: egui::Context,
    version: Arc<AtomicUsize>,
    rx: mpsc::Receiver<Request>,
    tx: mpsc::Sender<Response>,
) {
    let mut decoder = None;
    let mut current = None;
    for (id, path, action) in rx {
        let cancelled = || version.load(Ordering::Relaxed) != id;
        if cancelled() {
            continue;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Reply> {
            if current.as_ref() != Some(&path)
                || matches!(action, Action::Open)
                || decoder.is_none()
            {
                decoder = Some(oxide::open(&path, mode)?);
                current = Some(path.clone());
            }
            let d = decoder.as_deref_mut().unwrap();
            let mut message = String::new();
            let frame = match action {
                Action::Open | Action::Next => d.next(true, &cancelled)?,
                Action::Seek(t) => {
                    let (p, m) = seek(d, t, &cancelled)?;
                    message = m;
                    Some(p)
                }
                Action::Bench => {
                    let mut test = oxide::open(&path, mode)?;
                    message = benchmark(test.as_mut(), &cancelled)?;
                    None
                }
                Action::Save => unreachable!(),
            };
            Ok(Reply {
                frame,
                info: d.summary(),
                duration: d.duration(),
                message,
            })
        }))
        .unwrap_or_else(|_| {
            decoder = None;
            Err(anyhow::anyhow!(
                "The decoder panicked. Open the clip again."
            ))
        });
        if !cancelled() {
            if tx.send((id, action, result)).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    }
}

struct Texture {
    gl: Arc<glow::Context>,
    handle: glow::Texture,
    id: egui::TextureId,
}

impl Texture {
    fn new(frame: &mut eframe::Frame) -> Result<Self> {
        let gl = frame.gl().context("OpenGL unavailable")?.clone();
        // SAFETY: eframe owns the current context on the UI thread.
        let handle = unsafe { gl.create_texture() }.map_err(anyhow::Error::msg)?;
        let id = frame.register_native_glow_texture(handle);
        Ok(Self { gl, handle, id })
    }
    fn upload(&self, p: &Picture) {
        let gl = &self.gl;
        let [w, h] = p.size;
        assert_eq!(p.rgb.len(), w * h * 3);
        // SAFETY: The UI thread owns the current context. The input has exactly
        // three bytes per pixel with no row padding. Restore the renderer state.
        unsafe {
            let old = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let alignment = gl.get_parameter_i32(glow::UNPACK_ALIGNMENT);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.handle));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGB as i32,
                w as i32,
                h as i32,
                0,
                glow::RGB,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&p.rgb)),
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, alignment);
            gl.bind_texture(glow::TEXTURE_2D, old);
        }
    }
}

#[derive(Default)]
struct Stats {
    samples: VecDeque<(f64, Timing, f64)>,
    painted: Arc<AtomicUsize>,
    dropped: usize,
    late: usize,
    count: usize,
    lag: f64,
}

impl Stats {
    fn record(&mut self, elapsed: f64, lag: f64, interval: f64, timing: Timing, upload: f64) {
        if self.painted.load(Ordering::Relaxed) < self.count {
            self.dropped += 1;
        }
        self.count += 1;
        self.lag = lag.max(0.);
        if interval > 0. && lag >= interval {
            self.late += 1;
        }
        self.samples.push_back((elapsed, timing, upload));
        if self.samples.len() > 60 {
            self.samples.pop_front();
        }
    }
    fn report(&self) -> String {
        let n = self.samples.len() as f64;
        let Some((first, _, _)) = self.samples.front() else {
            return "Press Play to measure playback.".into();
        };
        let span = self.samples.back().unwrap().0 - first;
        let fps = if span > 0. { (n - 1.) / span } else { 0. };
        let avg =
            |f: fn(&Timing) -> f64| self.samples.iter().map(|(_, t, _)| f(t)).sum::<f64>() / n;
        let upload = self.samples.iter().map(|s| s.2).sum::<f64>() / n;
        format!(concat!("{:.1} fps · late {}/{} · dropped {} · lag {:.1} ms\n",
            "Mean ms: worker {:.2} (decode/submit {:.2} · readback {:.2} · layout {:.2} · RGB {:.2}) · upload call {:.2}"),
            fps,self.late,self.count,self.dropped,self.lag*1000.,avg(|t|t.worker),avg(|t|t.decode),avg(|t|t.readback),avg(|t|t.layout),avg(|t|t.rgb),upload)
    }
}

struct App {
    mode: Settings,
    stats: Stats,
    responses: mpsc::Sender<Response>,
    tx: mpsc::Sender<Request>,
    rx: mpsc::Receiver<Response>,
    version: Arc<AtomicUsize>,
    path: Option<PathBuf>,
    texture: Option<Texture>,
    frame: Option<Picture>,
    info: String,
    message: String,
    report: String,
    busy: Option<Action>,
    position: f64,
    duration: f64,
    clock: Option<(Instant, f64)>,
    pending: Option<Picture>,
    end: bool,
}

impl App {
    fn new(ctx: egui::Context, path: Option<PathBuf>, mode: Settings) -> Self {
        let (tx, requests) = mpsc::channel();
        let (responses, rx) = mpsc::channel();
        let version = Arc::new(AtomicUsize::new(0));
        let counter = version.clone();
        let worker_tx = responses.clone();
        std::thread::spawn(move || worker(mode, ctx, counter, requests, worker_tx));
        let mut app = Self {
            stats: Stats::default(),
            mode,
            tx,
            rx,
            responses,
            version,
            path: None,
            texture: None,
            frame: None,
            info: String::new(),
            message: String::new(),
            report: String::new(),
            busy: None,
            position: 0.,
            duration: 0.,
            clock: None,
            pending: None,
            end: false,
        };
        if let Some(p) = path {
            app.open(p);
        }
        app
    }
    fn open(&mut self, path: PathBuf) {
        self.path = Some(path);
        self.stats = Stats::default();
        self.frame = None;
        self.info.clear();
        self.report.clear();
        self.duration = 0.;
        self.position = 0.;
        self.clock = None;
        self.message = "Opening…".into();
        self.request(Action::Open);
    }
    fn request(&mut self, action: Action) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let id = self.version.fetch_add(1, Ordering::Relaxed) + 1;
        if !matches!(action, Action::Bench) {
            self.pending = None;
            self.end = false;
        }
        self.busy = Some(action);
        if self.tx.send((id, path, action)).is_err() {
            self.message = "Decoder stopped".into();
            self.busy = None;
        }
    }
    fn scrub(&mut self, pos: f64) {
        self.clock = None;
        self.position = pos.clamp(0., self.duration);
        self.message = "Seeking…".into();
        self.request(Action::Seek(self.position));
    }
    fn show(&mut self, p: Picture) {
        let t = Instant::now();
        if let Some(texture) = &self.texture {
            texture.upload(&p);
        }
        let upload = ms(t);
        if let Some((start, at)) = self.clock {
            let elapsed = start.elapsed().as_secs_f64();
            self.stats.record(
                elapsed,
                elapsed + at - p.at,
                p.at - self.position,
                p.timing,
                upload,
            );
        }
        self.position = p.at.max(0.);
        self.frame = Some(p);
    }
    fn tick(&mut self, ctx: &egui::Context) {
        while let Ok((id, action, result)) = self.rx.try_recv() {
            if id != self.version.load(Ordering::Relaxed) {
                continue;
            }
            self.busy = None;
            match result {
                Err(e) => {
                    self.clock = None;
                    self.message = format!("{e:#}");
                }
                Ok(r) if matches!(action, Action::Save) => self.message = r.message,
                Ok(r) => {
                    self.info = r.info;
                    self.duration = r.duration;
                    if matches!(action, Action::Bench) {
                        self.report = r.message;
                        self.message = "Benchmark complete".into();
                    } else if let Some(p) = r.frame {
                        if !matches!(action, Action::Next) {
                            self.message = r.message;
                        }
                        if matches!(action, Action::Next) && self.clock.is_some() {
                            self.pending = Some(p);
                        } else {
                            self.show(p);
                        }
                    } else {
                        self.clock = None;
                        self.end = true;
                        self.message = "End of video".into();
                    }
                }
            }
        }
        if let Some((start, at)) = self.clock {
            if let Some(p) = self.pending.as_ref() {
                let delay = p.at - at - start.elapsed().as_secs_f64();
                if delay > 0. {
                    ctx.request_repaint_after(Duration::from_secs_f64(delay.min(1.)));
                    return;
                }
                let frame = self.pending.take().unwrap();
                self.show(frame);
            }
            if self.busy.is_none() {
                self.request(Action::Next);
            }
        }
    }
    fn save(&mut self, ctx: egui::Context) {
        let (Some(p), Some(path)) = (&self.frame, &self.path) else {
            return;
        };
        let output = path.with_extension(format!("frame-{}ms.png", (p.at * 1000.).round() as i64));
        let pic = p.clone();
        self.busy = Some(Action::Save);
        self.clock = None;
        let id = self.version.fetch_add(1, Ordering::Relaxed) + 1;
        let tx = self.responses.clone();
        std::thread::spawn(move || {
            let result = pic.save(&output).context("Cannot save PNG").map(|_| Reply {
                frame: None,
                duration: 0.,
                info: String::new(),
                message: format!("Saved {}", output.display()),
            });
            let _ = tx.send((id, Action::Save, result));
            ctx.request_repaint();
        });
    }
}

fn time(t: f64) -> String {
    let ms = (t * 1000.).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.texture.is_none() {
            match Texture::new(frame) {
                Ok(t) => self.texture = Some(t),
                Err(e) => self.message = e.to_string(),
            }
        }
        self.draw(ctx);
    }
}

impl App {
    fn draw(&mut self, ctx: &egui::Context) {
        if let Some(p) = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone())) {
            self.open(p);
        }
        self.tick(ctx);
        let key = |k| ctx.input(|i| i.key_pressed(k));
        egui::TopBottomPanel::top("title").show(ctx, |ui| {
            ui.add_space(6.);
            ui.horizontal(|ui| {
                ui.heading("OxideAV");
                ui.label(self.mode.mode.label());
                ui.checkbox(&mut self.mode.stats, "Stats");
                ui.separator();
                if let Some(p) = &self.path {
                    ui.add(
                        egui::Label::new(p.file_name().unwrap_or_default().to_string_lossy())
                            .truncate(),
                    );
                } else {
                    ui.label("Video test");
                }
            });
            if !self.info.is_empty() {
                ui.label(&self.info);
            }
            if self.mode.stats {
                ui.monospace(self.stats.report());
            }
            if let Some(p) = &self.frame {
                ui.label(format!("Preview {}×{}", p.size[0], p.size[1]));
            }
            ui.add_space(5.);
        });
        egui::TopBottomPanel::bottom("controls").show(ctx, |ui| {
            ui.add_space(8.);
            ui.horizontal(|ui| {
                ui.monospace(time(self.position));
                ui.spacing_mut().slider_width = (ui.available_width() - 110.).max(40.);
                let mut t = self.position;
                let slider = egui::Slider::new(&mut t, 0.0..=self.duration)
                    .show_value(false)
                    .smart_aim(false);
                if ui.add_enabled(self.duration > 0., slider).changed() {
                    self.scrub(t);
                }
                ui.monospace(time(self.duration));
            });
            ui.horizontal_wrapped(|ui| {
                let ready = self.frame.is_some() && matches!(self.busy, None | Some(Action::Next));
                let label = if self.clock.is_some() {
                    "Pause"
                } else if self.end {
                    "Replay"
                } else {
                    "Play"
                };
                if ui.add_enabled(ready, egui::Button::new(label)).clicked()
                    || (ready && key(Key::Space) && !ctx.wants_keyboard_input())
                {
                    if self.clock.is_some() {
                        self.clock = None;
                    } else {
                        if self.end {
                            self.scrub(0.);
                        }
                        self.stats = Stats::default();
                        self.clock = Some((Instant::now(), self.position));
                        ctx.request_repaint();
                    }
                }
                for (label, k, delta) in
                    [("−5 s", Key::ArrowLeft, -5.), ("+5 s", Key::ArrowRight, 5.)]
                {
                    if ui
                        .add_enabled(self.duration > 0., egui::Button::new(label))
                        .clicked()
                        || (self.duration > 0. && key(k) && !ctx.wants_keyboard_input())
                    {
                        self.scrub(self.position + delta);
                    }
                }
                if ui
                    .add_enabled(ready && !self.end, egui::Button::new("Next frame"))
                    .clicked()
                {
                    self.clock = None;
                    if let Some(p) = self.pending.take() {
                        self.show(p);
                    } else if self.busy.is_none() {
                        self.request(Action::Next);
                    }
                }
                if ui
                    .add_enabled(ready && self.busy.is_none(), egui::Button::new("Save PNG"))
                    .clicked()
                {
                    self.save(ctx.clone());
                }
                if matches!(self.busy, Some(Action::Bench)) {
                    if ui.button("Cancel test").clicked() {
                        self.version.fetch_add(1, Ordering::Relaxed);
                        self.busy = None;
                        self.message = "Cancelled".into();
                    }
                } else if ui
                    .add_enabled(
                        self.path.is_some() && self.busy.is_none(),
                        egui::Button::new("Benchmark"),
                    )
                    .clicked()
                {
                    self.clock = None;
                    self.report.clear();
                    self.message = "Testing decoding and seeks…".into();
                    self.request(Action::Bench);
                }
                if ui.button("Copy report").clicked() {
                    let preview = self
                        .frame
                        .as_ref()
                        .map(|p| format!("{}×{}", p.size[0], p.size[1]))
                        .unwrap_or_else(|| "unavailable".into());
                    ctx.copy_text(format!(
                        "OxideAV\n{}\n{}\n{}\nPreview {preview}\n{}",
                        self.info,
                        self.message,
                        self.report,
                        self.stats.report()
                    ));
                }
                if !self.report.is_empty() && ui.button("Dismiss").clicked() {
                    self.report.clear();
                }
                if self.busy.is_some() && self.clock.is_none() {
                    ui.spinner();
                }
            });
            ui.label(if self.message.is_empty() {
                "Space: play or pause     ← / →: seek     Drag the timeline to scrub"
            } else {
                &self.message
            });
            if !self.report.is_empty() {
                ui.monospace(&self.report);
            }
            ui.add_space(6.);
        });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::from_rgb(13, 16, 21)))
            .show(ctx, |ui| {
                ui.centered_and_justified(|ui| {
                    if let (Some(t), Some(p)) = (&self.texture, &self.frame) {
                        let size = egui::vec2(p.size[0] as f32, p.size[1] as f32);
                        let scale = (ui.available_size() / size).min_elem();
                        let image = ui.image((t.id, size * scale));
                        let serial = self.stats.count;
                        if self.stats.painted.load(Ordering::Relaxed) < serial {
                            let painted = self.stats.painted.clone();
                            ui.painter().add(egui::PaintCallback {
                                rect: image.rect,
                                callback: Arc::new(eframe::egui_glow::CallbackFn::new(
                                    move |_, _| {
                                        painted.fetch_max(serial, Ordering::Relaxed);
                                    },
                                )),
                            });
                        }
                    } else {
                        ui.heading("Drop an MP4 or MKV video here");
                    }
                });
            });
    }
}

pub fn run(path: Option<PathBuf>, mode: Settings) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960., 680.])
            .with_min_inner_size([540., 420.]),
        ..Default::default()
    };
    eframe::run_native(
        "Pichouse · Video test",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc.egui_ctx.clone(), path, mode)))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playback_stats_track_late_and_unpainted_frames() {
        let mut stats = Stats::default();
        for i in 1..=70 {
            stats.record(
                i as f64 * 0.04,
                if i == 5 { 0.05 } else { 0. },
                0.04,
                Timing::default(),
                1.,
            );
            if i != 7 {
                stats.painted.store(i, Ordering::Relaxed);
            }
        }
        assert_eq!(stats.samples.len(), 60);
        assert_eq!((stats.late, stats.dropped), (1, 1));
        assert!(stats.report().contains("25.0 fps"));
    }
    #[test]
    fn drop_selects_path_without_a_display() {
        let ctx = egui::Context::default();
        let mut app = App::new(
            ctx.clone(),
            None,
            Settings {
                mode: crate::Mode::Software,
                ..Settings::default()
            },
        );
        let mut input = egui::RawInput::default();
        let path = PathBuf::from("/nonexistent/clip.mkv");
        input.dropped_files.push(egui::DroppedFile {
            path: Some(path.clone()),
            ..Default::default()
        });
        let _ = ctx.run(input, |ctx| app.draw(ctx));
        assert_eq!(app.path, Some(path));
    }

    #[test]
    fn earlier_seek_cannot_replace_newer_position() {
        let ctx = egui::Context::default();
        let mut app = App::new(ctx.clone(), None, Settings::default());
        app.version.store(2, Ordering::Relaxed);
        app.position = 9.;
        app.responses
            .send((1, Action::Seek(1.), Err(anyhow::anyhow!("stale"))))
            .unwrap();
        app.tick(&ctx);
        assert_eq!(app.position, 9.);
        assert!(app.message.is_empty());
        assert_eq!(time(3601.125), "01:00:01.125");
    }
}
