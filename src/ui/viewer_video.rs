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
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

mod controls;
mod preview;
mod stats;
use controls::{Controls, Pending, Progress};
pub use controls::{Fullscreen, Sound};

type Size = (u32, u32);
type Viewport = Arc<Mutex<Option<Size>>>;
type Image = Arc<RenderImage>;
type Output = Result<Presentation, String>;

struct Presentation {
    generation: u64,
    image: Option<Image>,
    progress: Progress,
}

struct Request {
    pending: Arc<Mutex<Pending>>,
    key: Key,
    viewport: Viewport,
    frames: Sender<Output>,
}

/// A slow file open can delay the next open. Keep only the latest request.
pub struct Worker(Sender<Request>, Sender<preview::Job>);

impl Worker {
    pub fn new(lib: Arc<Library>) -> Self {
        let (tx, rx) = bounded::<Request>(1);
        let previews = preview::worker(lib.clone());
        thread::spawn(move || {
            while let Ok(request) = rx.recv_blocking() {
                if let Err(error) = request.run(&lib) {
                    if !request.frames.is_closed() {
                        log::warn!("Video {}: {error}", request.key.id);
                        let _ = request.frames.force_send(Err(error));
                    }
                }
            }
        });
        Self(tx, previews)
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

    fn run(&self, lib: &Library) -> Result<(), String> {
        if self.frames.is_closed() {
            return Ok(());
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
            max_output_size: self.size(rotation),
            ..Default::default()
        };
        let mut player = pichouse_playback::open(path.into(), config).map_err(|e| e.to_string())?;
        let result = self.play(&mut *player, rotation, config.max_output_size);
        // Silence the output before the decoder threads finish.
        player.command(Command::Mute(true));
        result
    }

    fn play(
        &self,
        player: &mut dyn Playback,
        rotation: i32,
        mut size: Option<Size>,
    ) -> Result<(), String> {
        if self.frames.is_closed() {
            return Ok(());
        }
        let mut generation = 0;
        let mut image = None;
        let mut last_state = State::Loading;
        let mut last_update = Instant::now();
        let mut last_audio = false;
        let mut stats = stats::Stats::new(self.key.id);
        while !self.frames.is_closed() {
            let commands = std::mem::take(&mut *self.pending.lock().unwrap());
            if let Some((id, target, at)) = commands.apply(player) {
                generation = id;
                image = None;
                if let Some(s) = &mut stats {
                    s.seek = Some((target, at));
                }
            }
            let current = self.size(rotation);
            if size != current {
                size = current;
                player.command(Command::MaxOutputSize(size));
            }
            let update = player.poll().map_err(|e| e.to_string())?;
            for warning in update.warnings {
                log::warn!("Video {}: {warning}", self.key.id);
            }
            let new_frame = update.frame.is_some();
            if let Some(frame) = update.frame {
                if self.frames.is_closed() {
                    break;
                }
                image = Some(prepare(&frame, rotation)?);
                if let Some(s) = &mut stats {
                    s.ready(frame.pts);
                }
            }
            let status = player.status();
            if status.state == State::Failed
                || (status.state == State::Ended && image.is_none() && generation == 0)
            {
                return Err("Video playback failed".into());
            }
            if new_frame
                || status.state != last_state
                || status.audio_active != last_audio
                || (status.state == State::Playing
                    && last_update.elapsed() >= Duration::from_millis(250))
            {
                last_state = status.state;
                last_audio = status.audio_active;
                last_update = Instant::now();
                let progress = Progress {
                    state: status.state,
                    position: if status.state == State::Ended {
                        status.duration.unwrap_or(status.position)
                    } else {
                        status.position
                    },
                    duration: status.duration,
                    seekable: status.seekable,
                    audio: status.audio_active,
                };
                let message = Presentation {
                    generation,
                    image: image.clone(),
                    progress,
                };
                match self.frames.force_send(Ok(message)) {
                    Err(_) => break,
                    Ok(Some(Ok(old))) if new_frame && old.image.is_some() => {
                        if let Some(s) = &mut stats {
                            s.replaced += 1;
                        }
                    }
                    _ => (),
                }
                if let Some(s) = &mut stats {
                    s.sample(&status);
                }
            }
            // Retain the player at the end so that replay needs no new file open.
            let idle = matches!(status.state, State::Paused | State::Ended);
            thread::sleep(Duration::from_millis(if idle { 20 } else { 4 }));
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
    previews: preview::Previews,
    controls: Controls,
    focus: FocusHandle,
    pub fullscreen: bool,
    viewport: Viewport,
    frames: Receiver<Output>,
    image: Option<Image>,
    failed: bool,
    _task: Task<()>,
}

impl Video {
    pub fn new(
        worker: &Worker,
        photo: &Photo,
        sound: Sound,
        focus: FocusHandle,
        fullscreen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let controls = Controls::new(sound, window, cx);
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
                pending: controls.pending.clone(),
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
                        match result {
                            Ok(message) => {
                                if message.generation != video.controls.generation {
                                    return;
                                }
                                video.controls.update(message.progress, window, cx);
                                if let Some(image) = message.image {
                                    if video.image.as_ref().is_none_or(|old| old.id != image.id) {
                                        video.release_image(window, cx);
                                        video.image = Some(image);
                                    }
                                }
                            }
                            Err(_) => {
                                video.release_image(window, cx);
                                video.failed = true;
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            previews: preview::Previews::new(worker.1.clone(), key, window, cx),
            controls,
            focus,
            fullscreen,
            viewport,
            frames,
            image: None,
            failed,
            _task: task,
        }
    }

    fn release_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, Some(window));
        }
    }

    pub fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Sound {
        self.frames.close();
        self.previews.stop(window, cx);
        self.release_image(window, cx);
        self.controls.sound
    }
}

impl Render for Video {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = self.viewport.clone();
        let scale = window.scale_factor();
        div()
            .on_mouse_move(cx.listener(Self::motion))
            .relative()
            .size_full()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .map(|d| match &self.image {
                Some(image) => d.child(
                    img(image.clone())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
                None if self.failed => d.child("Cannot play this video"),
                None => d.child("Loading…"),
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
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .children(self.bar(cx))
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
                pending: Arc::new(Mutex::new(super::Pending {
                    playing: Some(true),
                    ..Default::default()
                })),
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
            old.frames.force_send(Ok(super::Presentation {
                generation: 0,
                image: Some(prepare(&frame(), rotation).unwrap()),
                progress: Default::default(),
            }))
        };
        assert!(matches!(send(0), Ok(None)));
        assert!(matches!(send(90), Ok(Some(_))));
        assert_eq!(
            rx.try_recv()
                .unwrap()
                .unwrap()
                .image
                .unwrap()
                .size(0)
                .height
                .0,
            2
        );
        rx.close();
        let (_new, next) = request(key);
        assert!(send(180).is_err());
        assert!(next.is_empty());
    }

    #[test]
    #[ignore = "Set PICHOUSE_VIEWER_CLIP to a seekable clip of at least four seconds"]
    fn repeated_seeks_and_replay() {
        use super::{Pending, State};
        use std::{thread, time::Instant};
        let _ = env_logger::try_init();
        let path = std::env::var_os("PICHOUSE_VIEWER_CLIP").unwrap();
        let (job, rx) = request(Key {
            id: 1,
            size: 1,
            mtime: 1,
        });
        let pending = job.pending.clone();
        let thread = thread::spawn(move || {
            let size = job.size(0);
            let mut player = pichouse_playback::open(
                path.into(),
                super::Config {
                    max_output_size: size,
                    ..Default::default()
                },
            )
            .unwrap();
            job.play(&mut *player, 0, size).unwrap();
        });
        let wait = |generation, state| {
            let start = Instant::now();
            loop {
                if let Ok(message) = rx.try_recv() {
                    let message = message.unwrap();
                    if message.generation == generation
                        && message.progress.state == state
                        && message.image.is_some()
                    {
                        return message.progress;
                    }
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "Timeout: {generation} {state:?}"
                );
                thread::sleep(Duration::from_millis(2));
            }
        };
        let duration = wait(0, State::Playing).duration.unwrap();
        assert!(duration >= Duration::from_secs(4));
        for (generation, seconds) in [(1, 2), (2, 1), (3, 3)] {
            let target = Duration::from_secs(seconds);
            *pending.lock().unwrap() = Pending {
                playing: Some(false),
                seek: Some((generation, target, Instant::now())),
                sound: None,
            };
            assert_eq!(wait(generation, State::Paused).position, target);
        }
        *pending.lock().unwrap() = Pending {
            playing: Some(true),
            seek: Some((4, duration - Duration::from_millis(500), Instant::now())),
            sound: None,
        };
        assert_eq!(wait(4, State::Ended).position, duration);
        pending.lock().unwrap().playing = Some(true);
        assert!(wait(4, State::Playing).position < Duration::from_secs(1));
        rx.close();
        thread.join().unwrap();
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
        while playing.recv_blocking().unwrap().unwrap().image.is_none() {}
        playing.close();
        let start = Instant::now();
        let rx = submit();
        let mut count = 0;
        let mut previous = None;
        loop {
            let message = rx.recv_blocking().unwrap().unwrap();
            let ended = message.progress.state == super::State::Ended;
            let Some(frame) = message.image.filter(|f| Some(f.id) != previous) else {
                if ended {
                    break;
                }
                continue;
            };
            previous = Some(frame.id);
            let size = frame.size(0);
            assert!(size.width.0 <= 640 && size.height.0 <= 360);
            if count == 0 {
                eprintln!("Rotation: {rotation}, size: {size:?}");
            }
            count += 1;
            if ended {
                break;
            }
        }
        rx.close();
        eprintln!("{count} frames in {:?}", start.elapsed());
        assert!(count > 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
