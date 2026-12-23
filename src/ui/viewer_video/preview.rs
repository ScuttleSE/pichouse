use super::*;
use std::{
    cell::Cell,
    collections::VecDeque,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

const LIMIT: usize = 32;
const INTERVAL: Duration = Duration::from_millis(100);
const IDLE: Duration = Duration::from_secs(5);

type Reply = (u64, u64, Image);

pub(super) struct Job {
    key: Key,
    target: Duration,
    generation: u64,
    latest: Arc<AtomicU64>,
    reply: Sender<Reply>,
}

impl Job {
    fn cancelled(&self) -> bool {
        self.reply.is_closed() || self.latest.load(Ordering::Acquire) != self.generation
    }
}

struct Decoder {
    session: Sender<Reply>,
    rotation: i32,
    player: Box<dyn Playback>,
}

impl Decoder {
    fn open(lib: &Library, job: &Job) -> Result<Self, String> {
        let (path, rotation) = lib
            .poster_source(job.key)
            .map_err(|e| e.to_string())?
            .ok_or("Video changed or missing")?;
        if job.cancelled() {
            return Err("Preview cancelled".into());
        }
        let size = if matches!(rotation, 90 | 270) {
            (180, 320)
        } else {
            (320, 180)
        };
        let player = pichouse_playback::open(
            path.into(),
            Config {
                disable_audio: true,
                max_output_size: Some(size),
                ..Default::default()
            },
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            session: job.reply.clone(),
            rotation,
            player,
        })
    }

    fn show(&mut self, job: &Job) -> Result<(), String> {
        let start = Instant::now();
        let frame = pichouse_playback::frame_at(&mut *self.player, job.target, || job.cancelled())
            .map_err(|e| e.to_string())?;
        let mut buffer = pixels(&frame, self.rotation)?;
        // Some decoders can return the source size.
        if buffer.width() > 320 || buffer.height() > 180 {
            buffer = image::DynamicImage::ImageRgba8(buffer)
                .thumbnail(320, 180)
                .into_rgba8();
        }
        if !job.cancelled() {
            let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                buffer
            )]));
            let _ = job
                .reply
                .force_send((job.generation, job.target.as_secs(), image));
            log::info!(
                "Preview {}: target {:?}, frame {:?}, elapsed {:?}, decoder {:?}",
                job.key.id,
                job.target,
                frame.pts,
                start.elapsed(),
                self.player.status().decoder
            );
        }
        Ok(())
    }
}

// All video sessions share one worker, even if a NAS read blocks during navigation.
pub(super) fn worker(lib: Arc<Library>) -> Sender<Job> {
    let (tx, rx) = bounded::<Job>(1);
    thread::spawn(move || {
        let mut decoder: Option<Decoder> = None;
        let mut idle = Instant::now();
        let mut next = Instant::now();
        loop {
            if decoder
                .as_ref()
                .is_some_and(|d| d.session.is_closed() || idle.elapsed() >= IDLE)
            {
                decoder = None;
            }
            if decoder.is_some() && rx.is_empty() && !rx.is_closed() {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
            thread::sleep(next.saturating_duration_since(Instant::now()));
            let Ok(job) = rx.recv_blocking() else { break };
            if job.cancelled() {
                continue;
            }
            next = Instant::now() + INTERVAL;
            if decoder
                .as_ref()
                .is_some_and(|d| !d.session.same_channel(&job.reply))
            {
                decoder = None;
            }
            let result = (|| {
                if decoder.is_none() {
                    decoder = Some(Decoder::open(&lib, &job)?);
                }
                decoder.as_mut().unwrap().show(&job)
            })();
            idle = Instant::now();
            if let Err(e) = result {
                if !job.cancelled() {
                    log::warn!("Preview {}: {e}", job.key.id);
                    decoder = None;
                }
            }
        }
    });
    tx
}

pub(super) struct Previews {
    pub bounds: Rc<Cell<Bounds<Pixels>>>,
    pub pointer: Option<(f32, Duration)>,
    key: Key,
    jobs: Sender<Job>,
    reply: Sender<Reply>,
    latest: Arc<AtomicU64>,
    cache: VecDeque<(u64, Image)>,
    _task: Task<()>,
}

impl Previews {
    pub fn new(jobs: Sender<Job>, key: Key, window: &mut Window, cx: &mut Context<Video>) -> Self {
        let (reply, rx) = bounded::<Reply>(1);
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok((generation, second, image)) = rx.recv().await {
                if this
                    .update_in(cx, |v, window, cx| {
                        let p = &mut v.previews;
                        if generation != p.latest.load(Ordering::Acquire) {
                            return;
                        }
                        if p.cache.len() == LIMIT {
                            let (_, old) = p.cache.pop_front().unwrap();
                            cx.drop_image(old, Some(window));
                        }
                        p.cache.push_back((second, image));
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            bounds: Default::default(),
            pointer: None,
            key,
            jobs,
            reply,
            latest: Default::default(),
            cache: VecDeque::new(),
            _task: task,
        }
    }

    pub fn image(&self, time: Duration) -> Option<Image> {
        self.cache
            .iter()
            .find(|(s, _)| *s == time.as_secs())
            .map(|(_, img)| img.clone())
    }

    pub fn request(&mut self, fraction: f32, time: Duration) {
        let old = self.pointer.replace((fraction, time));
        if old.is_some_and(|(_, t)| t.as_secs() == time.as_secs()) {
            return;
        }
        let generation = self.latest.fetch_add(1, Ordering::AcqRel) + 1;
        if self.image(time).is_none() {
            let _ = self.jobs.force_send(Job {
                key: self.key,
                target: Duration::from_secs(time.as_secs()),
                generation,
                latest: self.latest.clone(),
                reply: self.reply.clone(),
            });
        }
    }

    pub fn hide(&mut self) {
        self.pointer = None;
        self.latest.fetch_add(1, Ordering::AcqRel);
    }

    pub fn stop(&mut self, window: &mut Window, cx: &mut Context<Video>) {
        self.hide();
        self.reply.close();
        for (_, image) in self.cache.drain(..) {
            cx.drop_image(image, Some(window));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bounded, thread, Arc, AtomicU64, Duration, Instant, Job, Key, Library, Mutex, Ordering,
        Pending, Request, Worker,
    };

    #[test]
    fn obsolete_requests_and_closed_sessions_cancel() {
        let (reply, rx) = bounded(1);
        let job = Job {
            key: Key {
                id: 1,
                size: 0,
                mtime: 0,
            },
            target: Duration::ZERO,
            generation: 0,
            latest: Default::default(),
            reply,
        };
        assert!(!job.cancelled());
        job.latest.store(1, Ordering::Release);
        assert!(job.cancelled());
        let next = Job {
            generation: 1,
            ..job
        };
        assert!(!next.cancelled());
        rx.close();
        assert!(next.cancelled());
    }

    #[test]
    #[ignore = "Set PICHOUSE_VIEWER_CLIP to a local video of at least four seconds"]
    fn concurrent_previews() {
        let _ = env_logger::try_init();
        let source = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIEWER_CLIP").unwrap());
        let dir = std::env::temp_dir().join(format!("pichouse-preview-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::copy(&source, dir.join(source.file_name().unwrap())).unwrap();
        let lib = Arc::new(Library::open_at(dir.join("library.db")).unwrap());
        let id = pichouse::reconcile::reconcile_one_dir(&lib, &dir).added[0];
        assert_eq!(lib.probe_videos().unwrap(), 1);
        let p = lib.photo_by_id(id).unwrap().unwrap();
        let key = Key {
            id,
            size: p.size,
            mtime: p.mod_time,
        };
        let worker = Worker::new(lib);
        let (tx, active) = bounded(1);
        let pending = Arc::new(Mutex::new(Pending {
            playing: Some(true),
            ..Default::default()
        }));
        assert!(worker
            .0
            .force_send(Request {
                pending: pending.clone(),
                key,
                viewport: Arc::new(Mutex::new(Some((640, 360)))),
                frames: tx
            })
            .is_ok());
        while active.recv_blocking().unwrap().unwrap().image.is_none() {}
        let (reply, rx) = bounded(1);
        let latest = Arc::new(AtomicU64::new(0));
        for second in [3, 1, 0, 2] {
            let generation = latest.fetch_add(1, Ordering::AcqRel) + 1;
            assert!(worker
                .1
                .force_send(Job {
                    key,
                    target: Duration::from_secs(second),
                    generation,
                    latest: latest.clone(),
                    reply: reply.clone()
                })
                .is_ok());
            let start = Instant::now();
            let (g, t, image) = loop {
                if let Ok(result) = rx.try_recv() {
                    break result;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "No preview for {second}"
                );
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!((g, t), (generation, second));
            let size = image.size(0);
            assert!(size.width.0 <= 320 && size.height.0 <= 180);
            assert!(pending.lock().unwrap().seek.is_none());
        }
        rx.close();
        active.close();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
