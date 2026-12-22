//! Each video has a separate GPUI entity and a private frame channel.
use async_channel::{bounded, Receiver, Sender};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::{
    db::{video_thumbs::Key, Library},
    model::Photo,
};
use pichouse_playback::{Command, Config, Frame, Playback, State};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

type Size = (u32, u32);
type Viewport = Arc<Mutex<Option<Size>>>;
type Image = Arc<RenderImage>;
type Output = Result<(Image, Duration), String>;

const CAPTURE_COUNT: usize = 5;

// Keep the exact BGRA image that the worker sends to GPUI. Only the PNG writer copies pixels.
struct Capture {
    image: Image,
    file: i64,
    session: usize,
    index: usize,
    pts: Duration,
}

impl Capture {
    fn start() -> Option<Sender<Self>> {
        use std::os::unix::fs::DirBuilderExt;
        let dir = std::path::PathBuf::from(
            std::env::var_os("PICHOUSE_FRAMES").filter(|p| !p.is_empty())?,
        );
        let (tx, rx) = bounded::<Self>(CAPTURE_COUNT);
        thread::spawn(move || {
            if let Err(e) = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
            {
                log::warn!("Cannot create the video capture directory: {e}");
                return;
            }
            while let Ok(frame) = rx.recv_blocking() {
                let path = dir.join(format!(
                    "{}-session{:04}-file{}-frame{}-{}us-image{}.png",
                    std::process::id(),
                    frame.session,
                    frame.file,
                    frame.index,
                    frame.pts.as_micros(),
                    frame.image.id.0
                ));
                match frame.save(&path) {
                    Ok(()) => log::info!("Video capture: {}", path.display()),
                    Err(e) => log::warn!("Cannot save {}: {e}", path.display()),
                }
            }
        });
        Some(tx)
    }

    fn save(&self, path: &std::path::Path) -> image::ImageResult<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let size = self.image.size(0);
        let mut rgba = self
            .image
            .as_bytes(0)
            .ok_or(std::io::ErrorKind::InvalidData)
            .map_err(std::io::Error::from)?
            .to_vec();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let mut writer = std::io::BufWriter::new(file);
        image::write_buffer_with_format(
            &mut writer,
            &rgba,
            size.width.0 as u32,
            size.height.0 as u32,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        )?;
        writer.flush()?;
        Ok(())
    }
}

pub(crate) mod paint;

// Measure from selection. GPUI paint precedes submission to the compositor.
struct Timing {
    session: usize,
    start: Instant,
    paints: AtomicUsize,
}

impl Timing {
    fn start() -> Option<Arc<Self>> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        if !log::log_enabled!(log::Level::Info) {
            return None;
        }
        let timing = Arc::new(Self {
            session: NEXT.fetch_add(1, Ordering::Relaxed),
            start: Instant::now(),
            paints: AtomicUsize::new(0),
        });
        timing.event(format_args!("selected"));
        Some(timing)
    }

    fn event(&self, message: std::fmt::Arguments<'_>) {
        log::info!(
            "video-timing session={} +{:.2}ms {message}",
            self.session,
            self.start.elapsed().as_secs_f64() * 1000.0
        );
    }
}

struct Request {
    timing: Option<Arc<Timing>>,
    key: Key,
    viewport: Viewport,
    frames: Sender<Output>,
}

/// A slow file open can delay the next open. Keep only the latest request.
pub struct Worker(Sender<Request>);

impl Worker {
    pub fn new(lib: Arc<Library>) -> Self {
        let (tx, rx) = bounded::<Request>(1);
        thread::spawn(move || {
            let capture = Capture::start();
            let mut session = 0;
            while let Ok(request) = rx.recv_blocking() {
                session += 1;
                if let Err(error) = request.run(&lib, capture.as_ref(), session) {
                    if !request.frames.is_closed() {
                        log::warn!("Video {}: {error}", request.key.id);
                        let _ = request.frames.force_send(Err(error));
                    }
                }
            }
        });
        Self(tx)
    }
}

impl Request {
    fn size(&self, rotation: i32) -> Option<Size> {
        let (w, h) = (*self.viewport.lock().unwrap())?;
        Some(if matches!(rotation, 90 | 270) {
            (h, w)
        } else {
            (w, h)
        })
    }

    fn run(
        &self,
        lib: &Library,
        capture: Option<&Sender<Capture>>,
        session: usize,
    ) -> Result<(), String> {
        if self.frames.is_closed() {
            return Ok(());
        }
        if let Some(t) = &self.timing {
            t.event(format_args!("worker started"));
        }
        let (path, rotation) = lib
            .poster_source(self.key)
            .map_err(|e| e.to_string())?
            .ok_or("Video changed or missing")?;
        // Wait for the first layout before the decoder allocates its buffers.
        while self.size(rotation).is_none() && !self.frames.is_closed() {
            thread::sleep(Duration::from_millis(5));
        }
        if self.frames.is_closed() {
            return Ok(());
        }
        let config = Config {
            disable_audio: true,
            max_output_size: self.size(rotation),
            ..Default::default()
        };
        if let Some(t) = &self.timing {
            t.event(format_args!(
                "open size={:?} rotation={rotation}",
                config.max_output_size
            ));
        }
        let mut player = pichouse_playback::open(path.into(), config).map_err(|e| e.to_string())?;
        self.play(
            &mut *player,
            rotation,
            config.max_output_size,
            capture,
            session,
        )
    }

    fn play(
        &self,
        player: &mut dyn Playback,
        rotation: i32,
        mut size: Option<Size>,
        capture: Option<&Sender<Capture>>,
        session: usize,
    ) -> Result<(), String> {
        if self.frames.is_closed() {
            return Ok(());
        }
        let mut previous = None;
        if let Some(t) = &self.timing {
            let state = player.status().state;
            t.event(format_args!("play state={state:?}"));
            previous = Some(state);
        }
        player.command(Command::Play);
        let mut displayed = false;
        let mut traced = 0;
        let mut captured = 0;
        while !self.frames.is_closed() {
            let current = self.size(rotation);
            if size != current {
                size = current;
                player.command(Command::MaxOutputSize(size));
            }
            let update = player.poll().map_err(|e| e.to_string())?;
            let status = player.status();
            if previous != Some(status.state) {
                if let Some(t) = &self.timing {
                    t.event(format_args!(
                        "state={:?} position={:?}",
                        status.state, status.position
                    ));
                }
                previous = Some(status.state);
            }
            for warning in update.warnings {
                log::warn!("Video {}: {warning}", self.key.id);
            }
            if let Some(frame) = update.frame {
                if self.frames.is_closed() {
                    break;
                }
                let trace = self
                    .timing
                    .as_ref()
                    .filter(|t| traced < 20 && t.paints.load(Ordering::Relaxed) < 5);
                if let Some(t) = trace {
                    traced += 1;
                    t.event(format_args!(
                        "poll pts={:?} size={:?} state={:?} position={:?} decoder={:?}",
                        frame.pts,
                        frame.size(),
                        status.state,
                        status.position,
                        status.decoder
                    ));
                }
                let image = prepare(&frame, rotation)?;
                if let Some(tx) = capture.filter(|_| captured < CAPTURE_COUNT) {
                    captured += 1;
                    let job = Capture {
                        image: image.clone(),
                        file: self.key.id,
                        session,
                        index: captured,
                        pts: frame.pts,
                    };
                    if tx.try_send(job).is_err() {
                        log::warn!("Video capture skipped session {session} frame {captured}. The writer is busy or unavailable.");
                    }
                }
                if let Some(t) = trace {
                    t.event(format_args!(
                        "ready image={} pts={:?}",
                        image.id.0, frame.pts
                    ));
                }
                if self.frames.force_send(Ok((image, frame.pts))).is_err() {
                    break;
                }
                displayed = true;
            }
            match status.state {
                State::Ended if displayed => break,
                State::Ended | State::Failed => return Err("Video playback failed".into()),
                _ => thread::sleep(Duration::from_millis(4)),
            }
        }
        Ok(())
    }
}

// GPUI uses BGRA. Copy directly into the final orientation without a channel swap.
fn pixels(frame: &Frame, rotation: i32) -> Result<image::RgbaImage, String> {
    let (w, h) = frame.size();
    let src = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w, h, frame.bgra.as_ref())
        .filter(|_| w > 0 && h > 0)
        .ok_or("Invalid frame size")?;
    Ok(match rotation {
        90 => image::imageops::rotate90(&src),
        180 => image::imageops::rotate180(&src),
        270 => image::imageops::rotate270(&src),
        _ => image::RgbaImage::from_raw(w, h, frame.bgra.to_vec()).unwrap(),
    })
}

fn prepare(frame: &Frame, rotation: i32) -> Result<Image, String> {
    let buffer = pixels(frame, rotation)?;
    Ok(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(buffer)
    ])))
}

pub struct Video {
    timing: Option<Arc<Timing>>,
    last_paint: std::rc::Rc<std::cell::Cell<Option<usize>>>,
    viewport: Viewport,
    frames: Receiver<Output>,
    image: Option<(Image, Duration)>,
    failed: bool,
    _task: Task<()>,
}

impl Video {
    pub fn new(
        worker: &Worker,
        photo: &Photo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let timing = Timing::start();
        if let Some(t) = &timing {
            paint::select(t, photo.id);
        }
        let viewport = Viewport::default();
        let (tx, frames) = bounded(1);
        let key = Key {
            id: photo.id,
            size: photo.size,
            mtime: photo.mod_time,
        };
        let failed = worker
            .0
            .force_send(Request {
                timing: timing.clone(),
                key,
                viewport: viewport.clone(),
                frames: tx,
            })
            .is_err();
        let rx = frames.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(result) = rx.recv().await {
                if this
                    .update_in(cx, |video, window, cx| {
                        video.release_image(window, cx);
                        video.failed = result.is_err();
                        video.image = result.ok();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            timing,
            last_paint: Default::default(),
            viewport,
            frames,
            image: None,
            failed,
            _task: task,
        }
    }

    fn release_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((image, _)) = self.image.take() {
            cx.drop_image(image, Some(window));
        }
    }

    pub fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = &self.timing {
            t.event(format_args!("stop"));
        }
        self.frames.close();
        self.release_image(window, cx);
    }
}

impl Render for Video {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let viewport = self.viewport.clone();
        let scale = window.scale_factor();
        let trace = self
            .timing
            .as_ref()
            .filter(|t| t.paints.load(Ordering::Relaxed) < 5)
            .zip(self.image.as_ref())
            .map(|(t, (img, _))| (t.clone(), self.last_paint.clone(), img.id.0));
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .map(|d| match &self.image {
                Some((image, pts)) => d.child(paint::observe(
                    img(image.clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                    paint::Item::Frame(image.id.0, *pts),
                )),
                None if self.failed => d.child(paint::observe(
                    "Cannot play this video",
                    paint::Item::Label("error"),
                )),
                None => d
                    .bg(rgb(0x000000))
                    .when(log::log_enabled!(log::Level::Debug), |d| {
                        d.child(paint::marker("black background"))
                    }),
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        let width = (f32::from(bounds.size.width) * scale).ceil() as u32;
                        let height = (f32::from(bounds.size.height) * scale).ceil() as u32;
                        if width > 0 && height > 0 {
                            *viewport.lock().unwrap() = Some((width, height));
                        }
                    },
                    move |_, _, _, _| {
                        if let Some((t, last, id)) = trace {
                            if last.replace(Some(id)) != Some(id) {
                                let n = t.paints.fetch_add(1, Ordering::Relaxed) + 1;
                                t.event(format_args!("paint={n} image={id}"));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bounded, pixels, prepare, Arc, Duration, Frame, Key, Library, Mutex, Output, Receiver,
        Request, Worker,
    };

    fn frame() -> Frame {
        Frame {
            width: 2,
            height: 1,
            bgra: [1, 2, 3, 255, 4, 5, 6, 255].into(),
            pts: Duration::ZERO,
        }
    }

    #[test]
    fn capture_preserves_display_orientation_and_color() {
        let path =
            std::env::temp_dir().join(format!("pichouse-capture-{}.png", std::process::id()));
        let job = super::Capture {
            image: prepare(&frame(), 90).unwrap(),
            file: 1,
            session: 1,
            index: 1,
            pts: Duration::ZERO,
        };
        job.save(&path).unwrap();
        assert!(job.save(&path).is_err());
        let png = image::open(&path).unwrap().into_rgba8();
        std::fs::remove_file(path).unwrap();
        assert_eq!(png.dimensions(), (1, 2));
        assert_eq!(png.as_raw(), &[3, 2, 1, 255, 6, 5, 4, 255]);
        assert_eq!(job.image.as_bytes(0).unwrap(), frame().bgra.as_ref());
    }

    #[test]
    fn rotation_preserves_bgra_and_pixel_order() {
        let f = frame();
        for (angle, dimensions, first) in [
            (0, (2, 1), 1),
            (90, (1, 2), 1),
            (180, (2, 1), 4),
            (270, (1, 2), 4),
        ] {
            let image = pixels(&f, angle).unwrap();
            assert_eq!(image.dimensions(), dimensions);
            assert_eq!(&image.as_raw()[..4], &[first, first + 1, first + 2, 255]);
        }
        assert!(pixels(&Frame { width: 3, ..f }, 0).is_err());
    }

    fn request(key: Key) -> (Request, Receiver<Output>) {
        let (frames, rx) = bounded(1);
        let viewport = Arc::new(Mutex::new(Some((640, 360))));
        (
            Request {
                timing: super::Timing::start(),
                key,
                viewport,
                frames,
            },
            rx,
        )
    }

    #[test]
    fn keep_only_latest_frame_and_isolate_sessions() {
        let key = Key {
            id: 1,
            size: 1,
            mtime: 1,
        };
        let (old, rx) = request(key);
        assert_eq!(old.size(90), Some((360, 640)));
        let send = |rotation| {
            old.frames
                .force_send(Ok((prepare(&frame(), rotation).unwrap(), Duration::ZERO)))
        };
        assert!(matches!(send(0), Ok(None)));
        assert!(matches!(send(90), Ok(Some(_))));
        assert_eq!(rx.try_recv().unwrap().unwrap().0.size(0).height.0, 2);
        rx.close();
        let (_new, next) = request(key);
        assert!(send(180).is_err());
        assert!(next.is_empty());
    }

    #[test]
    #[ignore = "Set PICHOUSE_VIEWER_CLIP to a local video"]
    fn play_local_clip() {
        use std::{fs, path::PathBuf, time::Instant};
        let _ = env_logger::try_init();
        let source = PathBuf::from(std::env::var_os("PICHOUSE_VIEWER_CLIP").unwrap());
        let dir = std::env::temp_dir().join(format!("pichouse-viewer-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(source.file_name().unwrap());
        fs::copy(source, &path).unwrap();
        let lib = Arc::new(Library::open_at(dir.join("library.db")).unwrap());
        let id = pichouse::reconcile::reconcile_one_dir(&lib, &dir).added[0];
        assert_eq!(lib.probe_videos().unwrap(), 1);
        let p = lib.photo_by_id(id).unwrap().unwrap();
        let key = Key {
            id,
            size: p.size,
            mtime: p.mod_time,
        };
        let (_, rotation) = lib.poster_source(key).unwrap().unwrap();
        let worker = Worker::new(lib);
        let submit = || {
            let (job, rx) = request(key);
            assert!(worker.0.force_send(job).is_ok());
            rx
        };
        let cancelled = submit();
        cancelled.close();
        let playing = submit();
        assert!(playing.recv_blocking().unwrap().is_ok());
        playing.close();
        let start = Instant::now();
        let rx = submit();
        let mut count = 0;
        while let Ok(frame) = rx.recv_blocking() {
            let size = frame.unwrap().0.size(0);
            assert!(size.width.0 <= 640 && size.height.0 <= 360);
            if count == 0 {
                eprintln!("Rotation: {rotation}, size: {size:?}");
            }
            count += 1;
        }
        eprintln!("{count} frames in {:?}", start.elapsed());
        assert!(count > 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
