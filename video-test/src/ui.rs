use crate::{benchmark, oxide, seek, Picture};
use anyhow::{Context, Result};
use eframe::egui::{self, Key, TextureHandle};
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
    mode: crate::Mode,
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

struct App {
    mode: crate::Mode,
    responses: mpsc::Sender<Response>,
    tx: mpsc::Sender<Request>,
    rx: mpsc::Receiver<Response>,
    version: Arc<AtomicUsize>,
    path: Option<PathBuf>,
    texture: Option<TextureHandle>,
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
    fn new(ctx: egui::Context, path: Option<PathBuf>, mode: crate::Mode) -> Self {
        let (tx, requests) = mpsc::channel();
        let (responses, rx) = mpsc::channel();
        let version = Arc::new(AtomicUsize::new(0));
        let counter = version.clone();
        let worker_tx = responses.clone();
        std::thread::spawn(move || worker(mode, ctx, counter, requests, worker_tx));
        let mut app = Self {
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
        self.texture = None;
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
    fn show(&mut self, ctx: &egui::Context, p: Picture) {
        let image = egui::ColorImage::from_rgb(p.size, &p.rgb);
        if let Some(t) = &mut self.texture {
            t.set(image, egui::TextureOptions::LINEAR)
        } else {
            self.texture = Some(ctx.load_texture("frame", image, egui::TextureOptions::LINEAR));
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
                            self.show(ctx, p);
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
                self.show(ctx, frame);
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
        let pic = Picture {
            at: p.at,
            size: p.size,
            rgb: p.rgb.clone(),
        };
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
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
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
                ui.label(self.mode.label());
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
                        self.show(ctx, p);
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
                    ctx.copy_text(format!(
                        "OxideAV\n{}\n{}\n{}",
                        self.info, self.message, self.report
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
                    if let Some(t) = &self.texture {
                        let scale = (ui.available_size() / t.size_vec2()).min_elem();
                        ui.image((t.id(), t.size_vec2() * scale));
                    } else {
                        ui.heading("Drop an MP4 or MKV video here");
                    }
                });
            });
    }
}

pub fn run(path: Option<PathBuf>, mode: crate::Mode) -> Result<()> {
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
    fn drop_selects_path_without_a_display() {
        let ctx = egui::Context::default();
        let mut app = App::new(ctx.clone(), None, crate::Mode::Software);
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
        let mut app = App::new(ctx.clone(), None, crate::Mode::Hardware);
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
