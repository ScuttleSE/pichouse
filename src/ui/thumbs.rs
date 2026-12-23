//! Thumbnail texture cache for the grid. The cache loads thumbnails on the
//! background executor. It makes a missing thumbnail with the shared
//! `thumb::Generator`, so the first view of a photo writes the cache DB.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::*;
use pichouse::model::PhotoEdit;
use pichouse::thumb::Generator;
use smallvec::SmallVec;

const MAX_IMAGES: usize = 3000;
const BATCH: usize = 4;
const MAX_IN_FLIGHT: usize = 6;

#[derive(Clone)]
pub struct Request {
    pub id: i64,
    pub hash: String,
    pub path: PathBuf,
    pub rotation: i32,
    pub edit: PhotoEdit,
    pub lib: Arc<pichouse::db::Library>,
    pub key: pichouse::db::problems::Key,
}

#[derive(Default)]
pub struct ThumbCache {
    pub posters: crate::video_thumbs::Posters,
    images: HashMap<i64, Arc<RenderImage>>,
    lru: VecDeque<i64>,
    failed: HashSet<i64>,
    in_flight: HashSet<i64>,
    stale: HashSet<i64>,
    want: Vec<Request>,
    tasks: usize,
}

impl ThumbCache {
    pub fn get(&self, id: i64) -> Option<&Arc<RenderImage>> {
        self.images.get(&id)
    }

    pub fn len(&self) -> usize {
        self.images.len()
    }

    pub fn needs(&self, id: i64) -> bool {
        (!self.images.contains_key(&id) || self.stale.contains(&id)) && !self.failed.contains(&id) && !self.in_flight.contains(&id)
    }

    /// Replace the wish list. The first entries load first.
    pub fn set_wanted(&mut self, want: Vec<Request>) {
        self.want = want;
    }

    pub fn touch(&mut self, id: i64) {
        if let Some(pos) = self.lru.iter().rposition(|h| *h == id) {
            if pos + 64 < self.lru.len() {
                self.lru.remove(pos);
                self.lru.push_back(id);
            }
        }
    }

    /// Drop every image. Call this after a thumbnail size change.
    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        for (_, img) in self.images.drain() {
            cx.drop_image(img, Some(window));
        }
        self.lru.clear();
        self.failed.clear();
        self.want.clear();
    }

    /// Drop the images of remote photos (negative ids). A new remote list
    /// reuses the same ids for other assets.
    pub fn clear_remote(&mut self) {
        self.images.retain(|id, _| *id > 0);
        self.lru.retain(|id| *id > 0);
        self.failed.retain(|id| *id > 0);
        self.stale.retain(|id| *id > 0);
    }

    /// Drop the failed mark for a photo, so the next view loads it again.
    /// The old image stays on screen until the new one arrives.
    pub fn forget(&mut self, id: i64) {
        self.failed.remove(&id);
        if self.images.contains_key(&id) {
            self.stale.insert(id);
        }
    }

    pub fn invalidate(&mut self, id: i64, window: &mut Window, cx: &mut App) {
        if let Some(img) = self.images.remove(&id) {
            cx.drop_image(img, Some(window));
        }
        self.failed.remove(&id);
    }

    pub fn evict(&mut self, keep: &HashSet<i64>, window: &mut Window, cx: &mut App) {
        let mut guard = self.lru.len();
        while self.images.len() > MAX_IMAGES && guard > 0 {
            guard -= 1;
            let Some(id) = self.lru.pop_front() else { break };
            if keep.contains(&id) {
                self.lru.push_back(id);
                continue;
            }
            if let Some(img) = self.images.remove(&id) {
                cx.drop_image(img, Some(window));
            }
        }
    }
}

/// A view that owns a `ThumbCache`.
pub trait HasThumbs: 'static + Sized {
    fn thumbs(&mut self) -> &mut ThumbCache;
    fn generator(&self) -> Arc<Generator>;
}

/// Start load tasks until the in-flight limit is reached.
pub fn pump<T: HasThumbs>(this: &mut T, cx: &mut Context<T>) {
    let gen = this.generator();
    let cache = this.thumbs();
    while cache.tasks < MAX_IN_FLIGHT && !cache.want.is_empty() {
        let n = cache.want.len().min(BATCH);
        let batch: Vec<Request> = cache.want.drain(..n).collect();
        for r in &batch {
            cache.in_flight.insert(r.id);
        }
        cache.tasks += 1;
        let gen = gen.clone();
        let work = cx
            .background_executor()
            .spawn(async move { batch.into_iter().map(|r| (r.id, load(&gen, &r))).collect::<Vec<_>>() });
        cx.spawn(async move |this, cx| {
            let results = work.await;
            let _ = this.update(cx, |this, cx| {
                let cache = this.thumbs();
                cache.tasks -= 1;
                for (id, img) in results {
                    cache.in_flight.remove(&id);
                    cache.stale.remove(&id);
                    match img {
                        Some(img) => {
                            cache.lru.push_back(id);
                            if let Some(old) = cache.images.insert(id, img) {
                                cx.drop_image(old, None);
                            }
                        }
                        None => {
                            cache.failed.insert(id);
                        }
                    }
                }
                pump(this, cx);
                cx.notify();
            });
        })
        .detach();
    }
}

fn load(gen: &Generator, r: &Request) -> Option<Arc<RenderImage>> {
    use pichouse::db::problems::Problem;
    if r.path.to_string_lossy().starts_with("immich://") {
        let bytes = crate::immich_media::thumbnail(&r.lib, &r.path.to_string_lossy())?;
        let rgba = image::load_from_memory(&bytes).ok()?.into_rgba8();
        return Some(to_render_image(rgba));
    }
    let jpeg = match gen.get_edited(&r.hash, &r.path, r.rotation, &r.edit) {
        Ok(b) => b,
        Err(e) => {
            log::debug!("thumbnail failed for {}: {e}", r.path.display());
            r.lib.record_problem(r.key, pichouse::media_check::image_error(&e), Some(&e.to_string()));
            return None;
        }
    };
    let decoded = image::load_from_memory(&jpeg);
    let error = decoded.as_ref().err().map(ToString::to_string);
    r.lib.record_problem(r.key, Problem::Thumbnail, error.as_deref());
    let rgba = decoded.ok()?.into_rgba8();
    Some(to_render_image(rgba))
}

/// Convert an RGBA image to a GPUI image. GPUI wants BGRA pixel order.
pub fn to_render_image(mut rgba: image::RgbaImage) -> Arc<RenderImage> {
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let frames: SmallVec<[image::Frame; 1]> = SmallVec::from_elem(image::Frame::new(rgba), 1);
    Arc::new(RenderImage::new(frames))
}
