//! The thumbnail grid. A `uniform_list` renders only the visible rows.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::prelude::*;
use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::*;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use pichouse::model::{MediaFilter, Photo, PhotoEdit};

use pichouse::db::tags::TagState;
use crate::grid_cell::{self, CellCfg, Focus};
use crate::thumbs::{self, HasThumbs, Request, ThumbCache};
use crate::Shared;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Folder(i64),
    SquashedAlbum(i64),
    VirtualAlbum(i64),
    NewFiles,
    Missing,
    Problems(Option<pichouse::db::problems::Problem>),
    UnderDir(String, bool),
    Person(i64),
    Cluster(i64),
    Character(i64),
    StyleCluster(i64),
    /// Photos with ignored faces. True means stylised faces.
    Ignored(bool),
    /// Remote photos from Immich, with this title. `Grid::remote` holds them.
    Remote(String),
}

impl Source {
    /// The face tables that the face boxes of this source read.
    pub fn face_kind(&self) -> crate::faceboxes::Kind {
        use crate::faceboxes::Kind;
        match self {
            Source::Person(_) | Source::Cluster(_) | Source::Ignored(false) => Kind::Human,
            Source::Character(_) | Source::StyleCluster(_) | Source::Ignored(true) => Kind::Style,
            _ => Kind::Both,
        }
    }
}

pub enum GridEvent {
    FilterChanged,
    Open(Vec<Photo>, usize),
    Changed,
    NeedEnrich(Vec<i64>),
    ShowFolder(i64),
    LibraryChanged,
    Status(String),
    /// The tags of some photos changed. The root must refresh the properties panel.
    TagsChanged,
    /// Faces left the ignored state. Regroup them (true means stylised faces).
    Regroup(bool),
}

#[derive(Clone, Default)]
pub struct Filter {
    pub media: MediaFilter,
    text: String,
    tags: Arc<HashSet<i64>>,
}

impl Filter {
    pub fn matches(&self, p: &Photo) -> bool {
        self.media.accepts(p) && (self.text.is_empty()
            || (p.id != 0 && self.tags.contains(&p.id))
            || (!self.text.starts_with("tag:") && p.filename.to_lowercase().contains(&self.text)))
    }
}

#[cfg(test)]
mod filter_tests {
    use super::{Arc, Filter, HashSet, MediaFilter, Photo};

    #[test]
    fn media_and_search_use_the_same_album_items() {
        let items = [
            Photo { id: 1, filename: "Lake.jpg".into(), ..Default::default() },
            Photo { id: 2, filename: "Lake.MKV".into(), is_video: true, ..Default::default() },
            Photo { id: 3, filename: "trip.mp4".into(), is_video: true, ..Default::default() },
        ];
        let ids = |f: &Filter| items.iter().filter(|p| f.matches(p)).map(|p| p.id).collect::<Vec<_>>();
        let mut f = Filter::default();
        assert_eq!(ids(&f), [1, 2, 3]);
        f.text = "lake".into();
        f.media = MediaFilter::Videos;
        assert_eq!(ids(&f), [2]);
        f.tags = Arc::new(HashSet::from([3, 100]));
        assert_eq!(ids(&f), [2, 3]);
        f.text = "tag:lake".into();
        assert_eq!(ids(&f), [3]);
        f.media = MediaFilter::Photos;
        assert!(ids(&f).is_empty());
        f.text.clear();
        assert_eq!(ids(&f), [1]);
    }
}

pub struct Grid {
    motion: crate::smoothscroll::MotionRef,
    pub shared: Arc<Shared>,
    pub source: Option<Source>,
    pub sort: crate::grid_sort::Preference,
    photos: Arc<Vec<Photo>>,
    edits: HashMap<i64, PhotoEdit>,
    pub filter: Filter,
    durations: HashMap<i64, i64>,
    visible: Arc<Vec<usize>>,
    selected: HashSet<i64>,
    anchor: Option<usize>,
    cursor: Option<usize>,
    pub cell: f32,
    pub width: f32,
    thumbs: ThumbCache,
    scroll: UniformListScrollHandle,
    pub focus: FocusHandle,
    pub load_ms: u128,
    loading: bool,
    reload_pending: bool,
    generation: u64,
    enrich_asked: HashSet<i64>,
    cfg: CellCfg,
    tag_state: HashMap<i64, TagState>,
    crop_focus: HashMap<i64, Focus>,
    /// Face crops: photo id to (thumbnail pointer, cropped image).
    crops: HashMap<i64, (usize, Arc<RenderImage>)>,
    /// The photos with a finished face or character scan.
    face_scanned: HashSet<i64>,
    stash_badges: pichouse::db::StashBadges,
    /// True while the cells show the face boxes.
    pub show_faces: bool,
    face_boxes: HashMap<i64, Vec<crate::faceboxes::FaceBox>>,
    /// The photos of a `Source::Remote`.
    remote: Arc<Vec<Photo>>,
}

impl EventEmitter<GridEvent> for Grid {}

impl HasThumbs for Grid {
    fn thumbs(&mut self) -> &mut ThumbCache {
        &mut self.thumbs
    }
    fn generator(&self) -> Arc<pichouse::thumb::Generator> {
        self.shared.gen.clone()
    }
}

impl Grid {
    pub fn cancel_posters(&self) {
        self.thumbs.posters.cancel();
    }

    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let cell = shared.prefs().active_size() as f32 * 0.75 + 8.0;
        let cfg = CellCfg::load(&shared.lib);
        Grid {
            motion: Default::default(),
            shared,
            source: None,
            sort: Default::default(),
            photos: Arc::new(Vec::new()),
            edits: HashMap::new(),
            filter: Filter::default(),
            durations: HashMap::new(),
            visible: Arc::new(Vec::new()),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            cell,
            width: 800.0,
            thumbs: ThumbCache::default(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            load_ms: 0,
            loading: false,
            reload_pending: false,
            generation: 0,
            enrich_asked: HashSet::new(),
            cfg,
            tag_state: HashMap::new(),
            crop_focus: HashMap::new(),
            crops: HashMap::new(),
            face_scanned: HashSet::new(),
            stash_badges: Default::default(),
            show_faces: false,
            face_boxes: HashMap::new(),
            remote: Arc::new(Vec::new()),
        }
    }

    pub fn photo_count(&self) -> usize {
        self.visible.len()
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn cached_count(&self) -> usize {
        self.thumbs.len()
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn show(&mut self, source: Source, cx: &mut Context<Self>) {
        self.load(source, false, cx);
    }

    /// Query the current source again. Keep the selection and the scroll.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(src) = self.source.clone() {
            if !self.loading {
                self.load(src, true, cx);
            }
        }
    }

    pub fn request_reload(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.reload_pending = true;
        } else {
            self.reload(cx);
        }
    }

    fn load(&mut self, source: Source, keep: bool, cx: &mut Context<Self>) {
        log::debug!("grid: load {source:?} keep = {keep}");
        self.source = Some(source.clone());
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.reload_pending = false;
        cx.notify();
        let lib = self.shared.lib.clone();
        let max_age = self.shared.prefs().new_max_age_secs();
        let face_kind = if self.show_faces { Some(source.face_kind()) } else { None };
        let remote = self.remote.clone();
        let work = cx.background_executor().spawn(async move {
            let t = Instant::now();
            let sort = crate::grid_sort::Preference::load(&lib, &source);
            let mut photos = match source {
                Source::Folder(id) => lib.photos_in_folder(id),
                Source::SquashedAlbum(id) => lib.photos_in_album_tree(id),
                Source::VirtualAlbum(id) => lib.photos_in_virtual_album(id),
                Source::Missing => lib.photos_missing(),
                Source::Problems(kind) => lib.problem_files(kind),
                Source::UnderDir(dir, unassigned) => lib.photos_under_dir(&dir, unassigned),
                Source::NewFiles => lib
                    .new_photos_grouped(max_age)
                    .map(|g| g.into_iter().flat_map(|(_, p)| p).collect()),
                Source::Person(id) => lib.photos_of_person(id),
                Source::Cluster(id) => lib.photos_in_cluster(id),
                Source::Character(id) => lib.photos_of_character(id),
                Source::StyleCluster(id) => lib.photos_in_style_cluster(id),
                Source::Ignored(false) => lib.photos_with_ignored_faces(),
                Source::Ignored(true) => lib.photos_with_ignored_style_faces(),
                Source::Remote(_) => Ok((*remote).clone()),
            }
            .unwrap_or_else(|e| {
                log::warn!("grid query failed: {e}");
                Vec::new()
            });
            let ids: Vec<i64> = photos.iter().map(|p| p.id).collect();
            sort.apply(&lib, &mut photos, &ids);
            let (edits, edits_failed) = match lib.photo_edits_for_photos(&ids) {
                Ok(edits) => (edits, false),
                Err(e) => {
                    log::warn!("grid: edit query failed: {e}");
                    (Default::default(), true)
                }
            };
            let tag_state = lib.tag_state_for_photos(&ids).unwrap_or_default();
            let focus = lib.crop_focus_for_photos(&ids).unwrap_or_default();
            let scanned = lib.face_scanned_ids(&ids).unwrap_or_default();
            let video_ids: Vec<_> = photos.iter().filter(|p| p.is_video && p.id > 0).map(|p| p.id).collect();
            let stash_badges = lib.stash_badges(&video_ids).unwrap_or_default();
            let boxes = face_kind.map(|k| crate::faceboxes::load(&lib, &ids, k)).unwrap_or_default();
            let durations = lib.video_durations(photos.iter()).unwrap_or_default();
            (photos, sort, edits, edits_failed, tag_state, focus, scanned, stash_badges, boxes, durations, t.elapsed().as_millis())
        });
        cx.spawn(async move |this, cx| {
            let (photos, sort, edits, edits_failed, tag_state, focus, scanned, stash_badges, boxes, durations, ms) = work.await;
            log::debug!(
                "grid: query done, {} photos, {} with a focus face, in {ms} ms",
                photos.len(),
                focus.len()
            );
            let _ = this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    log::debug!("grid: stale result dropped");
                    return;
                }
                // Repeat the query with the original selection and scroll policy.
                if this.reload_pending {
                    if let Some(src) = this.source.clone() {
                        this.load(src, keep, cx);
                        return;
                    }
                }
                this.loading = false;
                this.load_ms = ms;
                if edits_failed {
                    window.push_notification(
                        Notification::warning(
                            "Could not load saved edits. Some previews may show the original photo.",
                        ),
                        cx,
                    );
                }
                if keep {
                    let ids: HashSet<i64> = photos.iter().map(|p| p.id).collect();
                    this.selected.retain(|id| ids.contains(id));
                    let old: HashMap<i64, &str> =
                        this.photos.iter().map(|p| (p.id, p.hash.as_str())).collect();
                    let changed: Vec<i64> = photos
                        .iter()
                        .filter(|p| old.get(&p.id).is_some_and(|h| *h != p.hash))
                        .map(|p| p.id)
                        .collect();
                    for id in changed {
                        this.thumbs.forget(id);
                    }
                } else {
                    this.selected.clear();
                    this.anchor = None;
                    this.cursor = None;
                    this.enrich_asked.clear();
                }
                let photo_id = |pos: Option<usize>| pos.and_then(|i| this.visible.get(i)).map(|&i| this.photos[i].id);
                let anchor = photo_id(this.anchor);
                let cursor = photo_id(this.cursor);
                this.sort = sort;
                this.photos = Arc::new(photos);
                this.edits = edits;
                this.durations = durations;
                this.tag_state = tag_state;
                this.crop_focus = focus;
                this.face_scanned = scanned;
                this.stash_badges = stash_badges;
                this.face_boxes = boxes;
                this.refilter();
                let position = |id: Option<i64>| id.and_then(|id| this.visible.iter().position(|&i| this.photos[i].id == id));
                this.anchor = position(anchor);
                this.cursor = position(cursor);
                if !keep {
                    this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                cx.emit(GridEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    /// Show remote photos (Immich). Each photo gets a negative id, so the
    /// caches and the selection can tell them apart.
    pub fn show_remote(&mut self, title: String, photos: Vec<Photo>, cx: &mut Context<Self>) {
        let photos: Vec<Photo> = photos
            .into_iter()
            .enumerate()
            .map(|(i, mut p)| {
                p.id = -(i as i64) - 1;
                p
            })
            .collect();
        self.remote = Arc::new(photos);
        self.thumbs.clear_remote();
        self.show(Source::Remote(title), cx);
    }

    /// Select the photos with these ids.
    pub fn select_ids(&mut self, ids: &HashSet<i64>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        self.selected = ids.clone();
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    /// Show or hide the face boxes. Showing them loads the boxes again.
    pub fn toggle_faces(&mut self, cx: &mut Context<Self>) {
        self.show_faces = !self.show_faces;
        log::debug!("grid: face boxes {}", self.show_faces);
        if self.show_faces {
            self.reload(cx);
        } else {
            self.face_boxes.clear();
            cx.notify();
        }
    }

    /// Report whether a box belongs to the person, character, or group of
    /// the current source. Such a box draws thick.
    fn box_is_scoped(&self, b: &crate::faceboxes::FaceBox) -> bool {
        match self.source {
            Some(Source::Person(id)) => !b.style && b.owner == id,
            Some(Source::Character(id)) => b.style && b.owner == id,
            Some(Source::Cluster(id)) => !b.style && b.owner == 0 && b.cluster == id,
            Some(Source::StyleCluster(id)) => b.style && b.owner == 0 && b.cluster == id,
            _ => false,
        }
    }

    pub fn set_media(&mut self, media: MediaFilter, cx: &mut Context<Self>) {
        if self.filter.media == media { return; }
        self.filter.media = media;
        self.filter_changed(cx);
    }

    fn filter_changed(&mut self, cx: &mut Context<Self>) {
        self.refilter();
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.emit(GridEvent::FilterChanged);
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    pub fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        let t = text.trim().to_lowercase();
        if t == self.filter.text { return; }
        self.filter.text = t.clone();
        self.filter.tags = Arc::default();
        self.filter_changed(cx);
        if t.is_empty() {
            return;
        }
        // The tag match needs the DB. Run it in the background.
        let lib = self.shared.lib.clone();
        let q = t.clone();
        let work = cx.background_executor().spawn(async move {
            match q.strip_prefix("tag:") {
                Some(name) => lib.photo_ids_with_tag(name.trim()).unwrap_or_default(),
                None => lib.search_photo_ids_by_tag(&q).unwrap_or_default(),
            }
        });
        cx.spawn(async move |this, cx| {
            let ids = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.filter.text != t {
                    return;
                }
                this.filter.tags = Arc::new(ids);
                this.filter_changed(cx);
            });
        })
        .detach();
    }

    /// Read the tag state of the shown photos again, in the background.
    pub fn refresh_tag_state(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.photos.iter().map(|p| p.id).collect();
        let lib = self.shared.lib.clone();
        let work = cx.background_executor().spawn(async move { lib.tag_state_for_photos(&ids).unwrap_or_default() });
        cx.spawn(async move |this, cx| {
            let st = work.await;
            let _ = this.update(cx, |this, cx| {
                this.tag_state = st;
                cx.notify();
            });
        })
        .detach();
        // A tag change can change a `tag:` result too.
        if !self.filter.text.is_empty() {
            let t = std::mem::take(&mut self.filter.text);
            self.set_filter(&t, cx);
        }
    }

    /// Read the cell settings again (crop, fade, margin, tag icon).
    pub fn reload_settings(&mut self, cx: &mut Context<Self>) {
        self.cfg = CellCfg::load(&self.shared.lib);
        cx.notify();
    }

    fn open_tags(&mut self, vix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&pix) = self.visible.get(vix) else { return };
        let id = self.photos[pix].id;
        let targets = if self.selected.contains(&id) {
            crate::tagpopover::Targets::new(self.visible.iter().map(|&i| &self.photos[i])
                .filter(|p| self.selected.contains(&p.id)))
        } else {
            crate::tagpopover::Targets::new([&self.photos[pix]])
        };
        let pop = crate::tagpopover::show(self.shared.lib.clone(), targets, window, cx);
        cx.subscribe(&pop, |this, _, _: &crate::tagpopover::TagPopoverEvent, cx| {
            this.refresh_tag_state(cx);
            cx.emit(GridEvent::TagsChanged);
        })
        .detach();
    }

    fn refilter(&mut self) {
        let v: Vec<usize> = self
            .photos
            .iter()
            .enumerate()
            .filter(|(_, p)| self.filter.matches(p))
            .map(|(i, _)| i)
            .collect();
        if !self.selected.is_empty() {
            self.selected = v.iter().map(|&i| self.photos[i].id)
                .filter(|id| self.selected.contains(id)).collect();
        }
        if v != *self.visible {
            self.anchor = None;
            self.cursor = None;
        }
        self.visible = Arc::new(v);
    }

    pub fn set_cell(&mut self, cell: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.cell = cell;
        self.thumbs.clear(window, cx);
        cx.notify();
    }

    fn columns(&self) -> usize {
        ((self.width / self.cell).floor() as usize).max(1)
    }

    fn click(&mut self, vix: usize, ev: &ClickEvent, cx: &mut Context<Self>) {
        let Some(&pix) = self.visible.get(vix) else { return };
        let id = self.photos[pix].id;
        let m = ev.modifiers();
        if ev.click_count() >= 2 {
            self.open(vix, cx);
            return;
        }
        if m.shift {
            let a = self.anchor.unwrap_or(vix);
            let (lo, hi) = (a.min(vix), a.max(vix));
            if !m.control {
                self.selected.clear();
            }
            for i in lo..=hi {
                self.selected.insert(self.photos[self.visible[i]].id);
            }
        } else if m.control {
            if !self.selected.insert(id) {
                self.selected.remove(&id);
            }
            self.anchor = Some(vix);
        } else {
            self.selected.clear();
            self.selected.insert(id);
            self.anchor = Some(vix);
        }
        self.cursor = Some(vix);
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    fn open(&mut self, vix: usize, cx: &mut Context<Self>) {
        let list: Vec<Photo> = self.visible.iter().map(|i| self.photos[*i].clone()).collect();
        if vix < list.len() {
            cx.emit(GridEvent::Open(list, vix));
        }
    }

    /// The photos in view order.
    pub fn visible_photos(&self) -> Vec<Photo> {
        self.visible.iter().map(|i| self.photos[*i].clone()).collect()
    }

    pub fn selected_photos(&self) -> Vec<Photo> {
        self.visible
            .iter()
            .map(|i| &self.photos[*i])
            .filter(|p| self.selected.contains(&p.id))
            .cloned()
            .collect()
    }

    /// Rotate photos 90 degrees clockwise. The rotation is stored in the DB
    /// only. The file does not change.
    pub fn rotate(&mut self, ids: &[i64], window: &mut Window, cx: &mut Context<Self>) {
        let set: HashSet<i64> = ids.iter().copied().collect();
        let mut photos = (*self.photos).clone();
        let mut work = Vec::new();
        for p in photos.iter_mut().filter(|p| !p.is_video && set.contains(&p.id)) {
            p.orientation = (p.orientation + 90) % 360;
            work.push((p.id, p.orientation, p.hash.clone()));
        }
        log::debug!("rotate {} photos", work.len());
        self.photos = Arc::new(photos);
        let lib = self.shared.lib.clone();
        let gen = self.shared.gen.clone();
        let task = cx.background_executor().spawn(async move {
            for (id, orient, hash) in &work {
                let _ = lib.set_orientation(*id, *orient);
                if !hash.is_empty() {
                    let _ = gen.invalidate(hash);
                }
            }
            work.into_iter().map(|w| w.0).collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let ids = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                for id in ids {
                    this.thumbs.invalidate(id, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn right_click(&mut self, vix: usize, cx: &mut Context<Self>) {
        let Some(&pix) = self.visible.get(vix) else { return };
        let id = self.photos[pix].id;
        if !self.selected.contains(&id) {
            self.selected.clear();
            self.selected.insert(id);
            self.anchor = Some(vix);
            self.cursor = Some(vix);
            cx.emit(GridEvent::Changed);
            cx.notify();
        }
    }

    /// The face crop of a thumbnail. It is made on first use and kept until
    /// the thumbnail changes.
    fn crop_for(
        &mut self,
        pid: i64,
        image: &Arc<RenderImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Arc<RenderImage>> {
        if !self.cfg.crop {
            return None;
        }
        let focus = *self.crop_focus.get(&pid)?;
        let key = Arc::as_ptr(image) as usize;
        if let Some((k, c)) = self.crops.get(&pid) {
            if *k == key {
                return Some(c.clone());
            }
        }
        let crop = grid_cell::make_crop(image, focus)?;
        if self.crops.len() > 4000 {
            for (_, (_, c)) in self.crops.drain() {
                cx.drop_image(c, Some(window));
            }
        }
        if let Some((_, old)) = self.crops.insert(pid, (key, crop.clone())) {
            cx.drop_image(old, Some(window));
        }
        Some(crop)
    }

    /// The stored edit of a photo changed. Read it again and redraw the cell.
    pub fn edit_changed(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(mut m) = self.shared.lib.photo_edits_for_photos(&[id]) {
            match m.remove(&id) {
                Some(e) => self.edits.insert(id, e),
                None => self.edits.remove(&id),
            };
        }
        self.thumbs.invalidate(id, window, cx);
        cx.notify();
    }

    pub fn edit_of(&self, id: i64) -> PhotoEdit {
        self.edits.get(&id).cloned().unwrap_or_default()
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let n = self.visible.len();
        if n == 0 {
            return;
        }
        let cols = self.columns();
        let cur = self.cursor.unwrap_or(0);
        let next = match ev.keystroke.key.as_str() {
            "left" => cur.saturating_sub(1),
            "right" => (cur + 1).min(n - 1),
            "up" => cur.saturating_sub(cols),
            "down" => (cur + cols).min(n - 1),
            "home" => 0,
            "end" => n - 1,
            "pageup" => cur.saturating_sub(cols * 4),
            "pagedown" => (cur + cols * 4).min(n - 1),
            "enter" => {
                self.open(cur, cx);
                return;
            }
            "a" if ev.keystroke.modifiers.control => {
                self.selected = self.visible.iter().map(|i| self.photos[*i].id).collect();
                cx.emit(GridEvent::Changed);
                cx.notify();
                return;
            }
            _ => return,
        };
        let id = self.photos[self.visible[next]].id;
        if ev.keystroke.modifiers.shift {
            let a = self.anchor.unwrap_or(cur);
            self.selected.clear();
            for i in a.min(next)..=a.max(next) {
                self.selected.insert(self.photos[self.visible[i]].id);
            }
        } else {
            self.selected.clear();
            self.selected.insert(id);
            self.anchor = Some(next);
        }
        self.cursor = Some(next);
        self.scroll.scroll_to_item(next / cols, ScrollStrategy::Nearest);
        cx.emit(GridEvent::Changed);
        cx.notify();
    }

    fn request(&self, pix: usize) -> Request {
        let p = &self.photos[pix];
        Request {
            id: p.id,
            hash: p.hash.clone(),
            path: p.path.clone().into(),
            rotation: p.orientation,
            edit: self.edit_of(p.id),
            lib: self.shared.lib.clone(),
            key: p.into(),
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cols = self.columns();
        let visible = self.visible.clone();
        let n = visible.len();
        let start = (range.start * cols).min(n);
        let end = (range.end * cols).min(n);
        let ahead = (range.end - range.start).max(1) * cols;
        let pre_start = start.saturating_sub(ahead);
        let pre_end = (end + ahead).min(n);

        let mut want = Vec::new();
        for vi in (start..end).chain(end..pre_end).chain((pre_start..start).rev()) {
            let pix = visible[vi];
            if !self.photos[pix].is_video && self.thumbs.needs(self.photos[pix].id) {
                want.push(self.request(pix));
            }
        }
        self.thumbs.set_wanted(want);
        let enrich: Vec<i64> = (start..end)
            .map(|vi| &self.photos[visible[vi]])
            .filter(|p| !p.is_video && p.id > 0 && p.scan_state == pichouse::model::PhotoScanState::Structured && !p.missing)
            .map(|p| p.id)
            .filter(|id| self.enrich_asked.insert(*id))
            .collect();
        if !enrich.is_empty() {
            cx.emit(GridEvent::NeedEnrich(enrich));
        }
        for vi in start..end {
            let id = self.photos[visible[vi]].id;
            self.thumbs.touch(id);
        }
        let keep: HashSet<i64> = (pre_start..pre_end).map(|vi| self.photos[visible[vi]].id).collect();
        self.thumbs.evict(&keep, window, cx);
        thumbs::pump(self, cx);

        let cell = px(self.cell);
        let margin = self.cfg.margin;
        let inner_side = (self.cell - 2.0 * margin - 4.0).max(1.0);
        let drag_ids: Vec<i64> = if self.selected.is_empty() {
            Vec::new()
        } else {
            self.selected_photos().iter().map(|p| p.id).collect()
        };
        let mut out = Vec::with_capacity(range.len());
        for row in range {
            let mut r = div().flex().flex_row().h(cell);
            for c in 0..cols {
                let vi = row * cols + c;
                if vi >= n {
                    break;
                }
                let p = &self.photos[visible[vi]];
                let pid = p.id;
                let tip_path = p.path.clone();
                let sel = self.selected.contains(&pid);
                let cur = self.cursor == Some(vi);
                let mut inner = div()
                    .id(("inner", vi))
                    .size_full()
                    .relative()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(0x26262b))
                    .border_2()
                    .border_color(if sel {
                        rgb(0x4a90e2)
                    } else if cur {
                        rgb(0x555566)
                    } else {
                        rgb(0x1c1c1f)
                    });
                if p.missing {
                    inner = inner.opacity(0.4);
                }
                if p.is_video {
                    if let Some(image) = self.thumbs.posters.get(p, &self.shared.videos) {
                        inner = inner.child(img(image).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Contain));
                    } else {
                        inner = inner.child(crate::video_thumbs::placeholder());
                    }
                    inner = inner.child(grid_cell::video_badges(self.durations.get(&pid).copied(), inner_side));
                    let matched = self.stash_badges.matched.contains(&pid);
                    if matched {
                        inner = inner.child(grid_cell::stash_badge(self.stash_badges.fans.contains(&pid)));
                    }
                    if self.stash_badges.fingerprinted.contains(&pid) {
                        inner = inner.child(grid_cell::fingerprint_badge(matched));
                    }
                } else if let (true, Some(image)) = (self.show_faces, self.thumbs.get(pid).cloned()) {
                    let size = image.size(0);
                    let rect = crate::faceboxes::fit(
                        size.width.0 as f32,
                        size.height.0 as f32,
                        inner_side,
                        inner_side,
                    );
                    inner = inner.child(img(image).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Contain));
                    for b in self.face_boxes.get(&pid).into_iter().flatten() {
                        inner = inner.child(crate::faceboxes::element(b, rect, self.box_is_scoped(b)));
                    }
                } else if let Some(image) = self.thumbs.get(pid).cloned() {
                    let crop = self.crop_for(pid, &image, window, cx);
                    inner = inner.child(grid_cell::thumb(&image, crop.as_ref(), &self.cfg, inner_side, vi));
                }
                if self.face_scanned.contains(&pid) {
                    inner = inner.child(grid_cell::face_badge());
                }
                let state = self.tag_state.get(&pid).copied();
                let show = grid_cell::icon_show(&self.cfg, state);
                if pid > 0 && !matches!(show, grid_cell::IconShow::Never) {
                    let hover_only = matches!(show, grid_cell::IconShow::Hover);
                    inner = inner.child(
                        div()
                            .when(hover_only, |d| {
                                d.opacity(0.0).group_hover(grid_cell::CELL_GROUP, |s| s.opacity(1.0))
                            })
                            .id(("tagicon", vi))
                            .absolute()
                            .top(px(2.0))
                            .right(px(2.0))
                            .cursor_pointer()
                            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(grid_cell::tooltip(state)).build(window, cx))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_tags(vi, window, cx);
                            }))
                            .child(grid_cell::tag_icon(self.cfg.shape, state)),
                    );
                }
                let payload = if sel { drag_ids.clone() } else { vec![pid] };
                let tip_shared = self.shared.clone();
                r = r.child(
                    div()
                        .id(("cell", vi))
                        .size(cell)
                        .p(px(margin))
                        .group(grid_cell::CELL_GROUP)
                        .tooltip(move |window, cx| crate::pathtip::build(&tip_shared, tip_path.clone(), window, cx))
                        .on_drag(crate::dnd::DraggedPhotos { ids: payload }, |d, _, _, cx| cx.new(|_| d.clone()))
                        .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| this.click(vi, ev, cx)))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, _, _, cx| this.right_click(vi, cx)),
                        )
                        .child(inner),
                );
            }
            out.push(r.into_any_element());
        }
        out
    }
}

// GPUI also calls render_rows to measure row zero. Only the decoration receives
// the actual visible range without those measurement calls.
struct PosterViewport(Entity<Grid>);

impl UniformListDecoration for PosterViewport {
    fn compute(
        &self,
        rows: Range<usize>,
        _: Bounds<Pixels>,
        _: Point<Pixels>,
        _: Pixels,
        _: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.0.update(cx, |grid, cx| {
            let cols = grid.columns();
            let end = (rows.end * cols).min(grid.visible.len());
            let start = (rows.start * cols).min(end);
            let photos = grid.visible[start..end].iter().map(|&i| &grid.photos[i]);
            grid.thumbs.posters.request(photos, &grid.shared.videos, cx);
        });
        div().into_any_element()
    }
}

impl Render for Grid {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.visible.len().div_ceil(self.columns());
        let body = if self.source.is_none() {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(0x777777))
                .child("Select a folder or an album")
                .into_any_element()
        } else if rows == 0 && !self.loading {
            self.cancel_posters();
            div().size_full().flex().items_center().justify_center().text_color(rgb(0x888888))
                .child("No matching files.").into_any_element()
        } else {
            div()
                .size_full()
                .relative()
                .child(
                    uniform_list("grid", rows, cx.processor(Self::render_rows))
                        .with_decoration(PosterViewport(cx.entity()))
                        .track_scroll(&self.scroll)
                        .size_full(),
                )
                .child(crate::smoothscroll::layer(&self.motion, &self.scroll))
                .child(gpui_kit::component::scroll::Scrollbar::vertical(&self.scroll))
                .into_any_element()
        };
        div()
            .id("grid-root")
            .key_context("Grid")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .p_2()
            .child(body)
            .context_menu({
                let grid = cx.entity().downgrade();
                move |menu, window, cx| crate::gridmenu::build(grid.clone(), menu, window, cx)
            })
    }
}
