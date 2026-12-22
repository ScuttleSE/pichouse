//! Alt-hover preview for the People and Characters tiles.
//!
//! While the pointer is on a tile and the user holds Alt, the tile shows a
//! random full photo thumbnail from the group. A new photo shows every
//! second. When the user releases Alt or the pointer leaves the tile, the
//! face crop comes back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use pichouse::model::Photo;

use crate::grid::Source;
use crate::Shared;

/// The poll interval of the Alt state while the pointer is on a tile.
const POLL: Duration = Duration::from_millis(100);
/// The interval between two random photos.
const STEP: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct AltPreview {
    /// The tile under the pointer, as the grid source of its photos.
    hovered: Option<Source>,
    /// Bumped on each hover change. An old poll task stops.
    gen: u64,
    photos: Option<Arc<Vec<Photo>>>,
    loading: bool,
    image: Option<Arc<RenderImage>>,
    last: Option<Instant>,
    rng: u64,
}

/// A view that shows Alt previews on its tiles.
pub trait HasAlt: Sized + 'static {
    fn alt(&mut self) -> &mut AltPreview;
    fn alt_shared(&self) -> Arc<Shared>;
}

impl AltPreview {
    /// The preview image of a tile, when the tile shows one now.
    pub fn image_for(&self, src: &Source) -> Option<Arc<RenderImage>> {
        (self.hovered.as_ref() == Some(src)).then(|| self.image.clone()).flatten()
    }

    fn next_rand(&mut self) -> u64 {
        if self.rng == 0 {
            self.rng = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(1)
                | 1;
        }
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }
}

/// The pointer entered (`on`) or left a tile.
pub fn hover<V: HasAlt>(v: &mut V, src: Source, on: bool, window: &mut Window, cx: &mut Context<V>) {
    let st = v.alt();
    if !on && st.hovered.as_ref() != Some(&src) {
        return;
    }
    st.gen += 1;
    st.photos = None;
    st.loading = false;
    st.last = None;
    if let Some(img) = st.image.take() {
        cx.drop_image(img, Some(window));
    }
    st.hovered = on.then_some(src);
    cx.notify();
    if !on {
        return;
    }
    let gen = st.gen;
    cx.spawn_in(window, async move |this, cx| loop {
        cx.background_executor().timer(POLL).await;
        let ok = this.update_in(cx, |v, window, cx| {
            if v.alt().gen != gen {
                return false;
            }
            tick(v, window.modifiers().alt, window, cx);
            true
        });
        if !matches!(ok, Ok(true)) {
            break;
        }
    })
    .detach();
}

fn tick<V: HasAlt>(v: &mut V, alt: bool, window: &mut Window, cx: &mut Context<V>) {
    let shared = v.alt_shared();
    let st = v.alt();
    if !alt {
        st.last = None;
        if let Some(img) = st.image.take() {
            cx.drop_image(img, Some(window));
            cx.notify();
        }
        return;
    }
    let Some(src) = st.hovered.clone() else { return };
    let gen = st.gen;
    let Some(photos) = st.photos.clone() else {
        if !st.loading {
            st.loading = true;
            let lib = shared.lib.clone();
            let work = cx.background_executor().spawn(async move { load_photos(&lib, &src) });
            cx.spawn(async move |this, cx| {
                let list = work.await;
                let _ = this.update(cx, |v, _| {
                    let st = v.alt();
                    if st.gen == gen {
                        st.photos = Some(Arc::new(list));
                    }
                });
            })
            .detach();
        }
        return;
    };
    if st.last.is_some_and(|t| t.elapsed() < STEP) {
        return;
    }
    let live: Vec<&Photo> = photos.iter().filter(|p| !p.missing).collect();
    if live.is_empty() {
        return;
    }
    let pick = live[(st.next_rand() % live.len() as u64) as usize].clone();
    st.last = Some(Instant::now());
    let thumbs = shared.gen.clone();
    let work = cx.background_executor().spawn(async move {
        let bytes = thumbs.get(&pick.hash, std::path::Path::new(&pick.path), pick.orientation).ok()?;
        let rgba = image::load_from_memory(&bytes).ok()?.to_rgba8();
        Some(crate::thumbs::to_render_image(rgba))
    });
    cx.spawn_in(window, async move |this, cx| {
        let Some(img) = work.await else { return };
        let _ = this.update_in(cx, |v, window, cx| {
            let st = v.alt();
            if st.gen != gen || !window.modifiers().alt {
                cx.drop_image(img, Some(window));
                return;
            }
            if let Some(old) = st.image.replace(img) {
                cx.drop_image(old, Some(window));
            }
            cx.notify();
        });
    })
    .detach();
}

/// The photos of a tile. The queries match the grid sources.
fn load_photos(lib: &pichouse::db::Library, src: &Source) -> Vec<Photo> {
    match src {
        Source::Person(id) => lib.photos_of_person(*id),
        Source::Cluster(id) => lib.photos_in_cluster(*id),
        Source::Character(id) => lib.photos_of_character(*id),
        Source::StyleCluster(id) => lib.photos_in_style_cluster(*id),
        _ => Ok(Vec::new()),
    }
    .unwrap_or_default()
}
