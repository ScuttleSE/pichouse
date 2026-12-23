//! One worker handles video requests for both library views.
use crate::thumbs::{to_render_image, HasThumbs};
use async_channel::{Receiver, Sender};
use gpui_kit::{Context, RenderImage};
use pichouse::{
    db::{
        self,
        video_thumbs::{Key, VideoThumbs},
        Library,
    },
    model::{Photo, PhotoScanState},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
};

type Image = Arc<RenderImage>;
type Stats = Result<(u64, u64), String>;

pub fn placeholder() -> gpui_kit::Div {
    use gpui_kit::{prelude::*, *};
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(rgb(0xaaaaaa))
        .child("Video")
}

enum Job {
    Choose(Key, Option<i64>, Sender<Result<(), String>>),
    Load(Key, Arc<AtomicBool>, Sender<Option<Image>>),
    Maintenance(bool, Sender<Stats>),
}

pub struct Worker {
    jobs: Sender<Job>,
    epoch: Arc<AtomicU64>,
}

impl Worker {
    pub fn new(lib: Arc<Library>) -> Self {
        Self::start(lib, db::data_dir)
    }

    fn start(
        lib: Arc<Library>,
        directory: impl Fn() -> std::io::Result<std::path::PathBuf> + Send + 'static,
    ) -> Self {
        let (jobs, rx) = async_channel::bounded(12);
        let epoch = Arc::new(AtomicU64::new(0));
        let generation = epoch.clone();
        std::thread::Builder::new()
            .name("video-posters".into())
            .spawn(move || {
                let mut cache = None;
                while let Ok(job) = rx.recv_blocking() {
                    if let Job::Load(_, stop, _) = &job {
                        if stop.load(Ordering::Relaxed) {
                            continue;
                        }
                    }
                    let db = open(&mut cache, &directory);
                    match job {
                        Job::Choose(key, choice, reply) => {
                            let result = db.map_err(|e| e.to_string()).and_then(|db| {
                                from_library(&lib, db, key, choice, || false)?;
                                if !lib
                                    .set_video_poster(key, choice)
                                    .map_err(|e| e.to_string())?
                                {
                                    return Err("Video changed".into());
                                }
                                generation.fetch_add(1, Ordering::Release);
                                Ok(())
                            });
                            let _ = reply.try_send(result);
                        }
                        Job::Maintenance(clear, reply) => {
                            let result = db.and_then(|db| {
                                if clear {
                                    db.clear()?;
                                    generation.fetch_add(1, Ordering::Release);
                                }
                                db.stats()
                            });
                            let _ = reply.try_send(result.map_err(|e| e.to_string()));
                        }
                        Job::Load(key, stop, reply) => {
                            let result = db.map_err(|e| e.to_string()).and_then(|db| {
                                let cancelled =
                                    || stop.load(Ordering::Relaxed) || reply.is_closed();
                                let choice = lib.video_positions(key).map_err(|e| e.to_string())?.0;
                                from_library(&lib, db, key, choice, cancelled)
                            });
                            if let Err(e) = &result {
                                log::debug!("Video poster {}: {e}", key.id);
                            }
                            let _ = reply.try_send(result.ok());
                        }
                    }
                }
            })
            .expect("Cannot start the video thumbnail worker");
        Self { jobs, epoch }
    }

    pub fn maintenance(&self, clear: bool) -> Receiver<Stats> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = self.jobs.try_send(Job::Maintenance(clear, tx));
        rx
    }

    pub fn review_poster(&self, p: &Photo, stop: Arc<AtomicBool>) -> impl std::future::Future<Output = Option<Image>> + 'static {
        let jobs = self.jobs.clone();
        let key = Key { id: p.id, size: p.size, mtime: p.mod_time };
        async move {
            let (tx, rx) = async_channel::bounded(1);
            jobs.send(Job::Load(key, stop, tx)).await.ok()?;
            rx.recv().await.ok().flatten()
        }
    }

    pub fn choose(&self, key: Key, choice: Option<i64>) -> Receiver<Result<(), String>> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = self.jobs.try_send(Job::Choose(key, choice, tx));
        rx
    }
}

fn from_library(
    lib: &Library,
    db: &VideoThumbs,
    key: Key,
    choice: Option<i64>,
    cancelled: impl Fn() -> bool,
) -> Result<Image, String> {
    let source = lib
        .poster_source(key)
        .map_err(|e| e.to_string())?
        .ok_or("Video changed")?;
    let (path, rotation) = &source;
    let result = load(
        db,
        key,
        *rotation,
        choice,
        || {
            log::debug!("Extract video poster {}", key.id);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match choice {
                Some(us) => pichouse_playback::selected_frame(
                    path.as_ref(),
                    std::time::Duration::from_micros(us.max(0) as u64),
                    Some((640, 640)),
                    &cancelled,
                ),
                None => pichouse_playback::poster(path.as_ref(), &cancelled),
            }))
            .map_err(|_| "The video decoder stopped")?
            .map_err(|e| e.to_string())
        },
        || !cancelled() && lib.poster_source(key).ok().flatten().as_ref() == Some(&source),
    );
    if !cancelled() && !matches!(&result, Err(e) if e == "Stale video poster") {
        lib.record_problem(key, pichouse::db::problems::Problem::Thumbnail, result.as_ref().err().map(String::as_str));
    }
    result
}

fn open(
    cache: &mut Option<VideoThumbs>,
    directory: impl Fn() -> std::io::Result<std::path::PathBuf>,
) -> db::Result<&VideoThumbs> {
    if cache.is_none() {
        *cache = Some(VideoThumbs::open_at(&directory()?)?);
    }
    Ok(cache.as_ref().unwrap())
}

fn load(
    db: &VideoThumbs,
    key: Key,
    rotation: i32,
    choice: Option<i64>,
    extract: impl FnOnce() -> Result<pichouse_playback::Frame, String>,
    current: impl Fn() -> bool,
) -> Result<Image, String> {
    if let Some(bytes) = db.get(key, rotation, choice).map_err(|e| e.to_string())? {
        if let Ok(img) = image::load_from_memory(&bytes) {
            return Ok(to_render_image(img.into_rgba8()));
        }
    }
    let frame = extract()?;
    let pts_ms = frame.pts.as_millis() as i64;
    if frame.width == 0 || frame.height == 0 {
        return Err("Empty video frame".into());
    }
    let mut rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra.to_vec())
        .ok_or("Invalid video frame")?;
    for p in rgba.pixels_mut() {
        p.0.swap(0, 2);
    }
    let img = image::DynamicImage::ImageRgba8(rgba);
    let img = if img.width() > 640 || img.height() > 640 {
        img.thumbnail(640, 640)
    } else {
        img
    };
    let img = match rotation {
        90 => img.rotate90(),
        180 => img.rotate180(),
        270 => img.rotate270(),
        _ => img,
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 87)
        .encode_image(&img.to_rgb8())
        .map_err(|e| e.to_string())?;
    if !current() {
        return Err("Stale video poster".into());
    }
    db.put(key, rotation, choice, pts_ms, &jpeg)
        .map_err(|e| e.to_string())?;
    Ok(to_render_image(img.into_rgba8()))
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct Version(Key, bool, u64);

#[derive(Default)]
pub struct Posters {
    active: HashMap<Version, Arc<AtomicBool>>,
    images: HashMap<Version, Option<Image>>,
}

impl Posters {
    pub fn cancel(&self) {
        for stop in self.active.values() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    fn version(p: &Photo, worker: &Worker) -> Version {
        Version(
            Key {
                id: p.id,
                size: p.size,
                mtime: p.mod_time,
            },
            p.scan_state == PhotoScanState::Done,
            worker.epoch.load(Ordering::Acquire),
        )
    }

    pub fn get(&self, p: &Photo, worker: &Worker) -> Option<Image> {
        self.images
            .get(&Self::version(p, worker))
            .cloned()
            .flatten()
    }

    fn cancel_hidden(&self, keep: &HashSet<Version>) {
        for (key, stop) in &self.active {
            if !keep.contains(key) {
                stop.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Each view can submit up to four requests. Cancel requests that left the viewport.
    pub fn request<'a, T: HasThumbs>(
        &mut self,
        photos: impl Iterator<Item = &'a Photo>,
        worker: &Worker,
        cx: &mut Context<T>,
    ) {
        let visible: Vec<_> = photos
            .filter(|p| p.is_video && !p.missing)
            .map(|p| Self::version(p, worker))
            .collect();
        if visible.is_empty() && self.active.is_empty() {
            return;
        }
        let keep: HashSet<_> = visible.iter().copied().collect();
        self.cancel_hidden(&keep);
        if self.images.len() > 96 {
            self.images.retain(|key, img| {
                if keep.contains(key) {
                    return true;
                }
                if let Some(img) = img.take() {
                    cx.drop_image(img, None);
                }
                false
            });
        }
        for version in visible {
            if self.active.len() >= 4 {
                break;
            }
            if self.images.contains_key(&version) || self.active.contains_key(&version) {
                continue;
            }
            let stop = Arc::new(AtomicBool::new(false));
            let (tx, rx) = async_channel::bounded(1);
            if worker
                .jobs
                .try_send(Job::Load(version.0, stop.clone(), tx))
                .is_err()
            {
                break;
            }
            self.active.insert(version, stop.clone());
            cx.spawn(async move |this, cx| {
                let img = rx.recv().await.ok().flatten();
                let _ = this.update(cx, |this, cx| {
                    let view = &mut this.thumbs().posters;
                    view.active.remove(&version);
                    if !stop.load(Ordering::Relaxed) {
                        view.images.insert(version, img);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stationary_viewport_keeps_both_jobs_until_scroll() {
        let mut posters = Posters::default();
        let version = |id| {
            Version(
                Key {
                    id,
                    size: 1,
                    mtime: 1,
                },
                true,
                0,
            )
        };
        let (a, b) = (version(1), version(2));
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        posters.active.insert(a, first.clone());
        posters.active.insert(b, second.clone());
        let viewport = HashSet::from([a, b]);

        // Replay the old callback sequence. A measurement of row zero cancels
        // both jobs when the videos are in later rows.
        let measured = HashSet::new();
        for range in [&measured, &measured, &viewport] {
            posters.cancel_hidden(range);
        }
        assert!(first.swap(false, Ordering::Relaxed));
        assert!(second.swap(false, Ordering::Relaxed));

        // The viewport callback only receives the final visible range.
        for _ in 0..100 {
            posters.cancel_hidden(&viewport);
        }
        assert!(!first.load(Ordering::Relaxed));
        assert!(!second.load(Ordering::Relaxed));
        posters.cancel_hidden(&HashSet::from([b]));
        assert!(first.load(Ordering::Relaxed));
        assert!(!second.load(Ordering::Relaxed));
    }

    #[test]
    #[ignore = "Set PICHOUSE_POSTER_CLIP to a local video"]
    fn worker_reuses_poster_without_the_source() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("pichouse-worker-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.mp4");
        fs::copy(std::env::var_os("PICHOUSE_POSTER_CLIP").unwrap(), &path).unwrap();
        let lib = Arc::new(Library::open_at(dir.join("library.db")).unwrap());
        let id = pichouse::reconcile::reconcile_one_dir(&lib, &dir).added[0];
        assert_eq!(lib.probe_videos().unwrap(), 1);
        let p = lib.photo_by_id(id).unwrap().unwrap();
        let key = Key {
            id,
            size: p.size,
            mtime: p.mod_time,
        };
        let base = dir.clone();
        let worker = Worker::start(lib.clone(), move || Ok(base.clone()));
        assert!(!dir.join("video-thumbs.db").exists());
        let request = |key| {
            let (tx, rx) = async_channel::bounded(1);
            worker
                .jobs
                .try_send(Job::Load(key, Arc::new(AtomicBool::new(false)), tx))
                .unwrap();
            rx.recv_blocking().unwrap()
        };
        let first = request(key).unwrap();
        assert!(first.size(0).width.0 <= 640 && first.size(0).height.0 <= 640);
        let choose = |choice| worker.choose(key, choice).recv_blocking().unwrap().unwrap();
        choose(Some(2_000_000));
        assert_eq!(lib.video_positions(key).unwrap().0, Some(2_000_000));
        let db = VideoThumbs::open_at(&dir).unwrap();
        let rotation = lib.poster_source(key).unwrap().unwrap().1;
        assert!(db.get(key, rotation, None).unwrap().is_none());
        assert!(db.get(key, rotation, Some(2_000_000)).unwrap().is_some());
        worker.maintenance(true).recv_blocking().unwrap().unwrap();
        assert!(request(key).is_some());
        assert!(db.get(key, rotation, Some(2_000_000)).unwrap().is_some());
        choose(None);
        assert_eq!(lib.video_positions(key).unwrap().0, None);
        assert!(db.get(key, rotation, None).unwrap().is_some());
        drop(db);
        fs::remove_file(&path).unwrap();
        assert_eq!(request(key).unwrap().size(0), first.size(0));
        assert!(request(Key {
            size: key.size + 1,
            ..key
        })
        .is_none());
        assert_eq!(
            worker
                .maintenance(false)
                .recv_blocking()
                .unwrap()
                .unwrap()
                .0,
            1
        );
        assert_eq!(
            worker.maintenance(true).recv_blocking().unwrap().unwrap(),
            (0, 0)
        );
        assert_eq!(lib.photo_by_id(id).unwrap().unwrap(), p);
        assert!(request(key).is_none());
        drop(worker);
        drop(lib);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reuse_poster_and_reject_stale_frames() {
        let dir = std::env::temp_dir().join(format!("pichouse-poster-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = VideoThumbs::open_at(&dir).unwrap();
        let key = Key {
            id: 1,
            size: 2,
            mtime: 3,
        };
        let frame = || {
            Ok(pichouse_playback::Frame {
                width: 1280,
                height: 720,
                pts: Duration::from_millis(500),
                bgra: [10u8, 20, 230, 255].repeat(1280 * 720).into(),
            })
        };
        assert!(load(&db, key, 90, None, frame, || false).is_err());
        assert_eq!(db.stats().unwrap(), (0, 0));
        let mut opens = 0;
        for _size in [100, 200, 300, 100] {
            let poster = load(
                &db,
                key,
                90,
                None,
                || {
                    opens += 1;
                    frame()
                },
                || true,
            )
            .unwrap();
            let size = poster.size(0);
            assert_eq!((size.width.0, size.height.0), (360, 640));
        }
        assert_eq!(opens, 1);
        let bytes = db.get(key, 90, None).unwrap().unwrap();
        let img = image::load_from_memory(&bytes).unwrap().into_rgb8();
        assert!(img.get_pixel(0, 0)[0] > 220);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
