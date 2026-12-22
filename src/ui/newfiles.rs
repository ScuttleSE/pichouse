//! The New Files view: recently added photos grouped by folder. A `list`
//! renders only the visible header and thumbnail rows.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::{Folder, Photo, PhotoEdit};

use crate::thumbs::{self, HasThumbs, Request, ThumbCache};
use crate::Shared;

const HEADER_H: f32 = 48.0;

pub enum NewFilesEvent {
    Open(Vec<Photo>, usize),
    SelectionChanged(Vec<Photo>),
    #[allow(dead_code)]
    LibraryChanged,
}

#[derive(Clone, Copy)]
enum Item {
    Header(usize),
    /// A row of photos: flat index range.
    Row(usize, usize),
}

pub struct NewFilesView {
    motion: crate::smoothscroll::MotionRef,
    shared: Arc<Shared>,
    folders: Vec<Folder>,
    /// Flat photo range of each folder.
    ranges: Vec<(usize, usize)>,
    photos: Arc<Vec<Photo>>,
    edits: HashMap<i64, PhotoEdit>,
    items: Vec<Item>,
    items_cols: usize,
    selected: HashSet<i64>,
    anchor: Option<usize>,
    pub cell: f32,
    pub width: f32,
    thumbs: ThumbCache,
    list: ListState,
    acc: Vec<Request>,
    video_rows: Vec<usize>,
    keep: HashSet<i64>,
    loading: bool,
    generation: u64,
    max_age_changed: bool,
}

impl EventEmitter<NewFilesEvent> for NewFilesView {}

impl HasThumbs for NewFilesView {
    fn thumbs(&mut self) -> &mut ThumbCache {
        &mut self.thumbs
    }
    fn generator(&self) -> Arc<pichouse::thumb::Generator> {
        self.shared.gen.clone()
    }
}

impl NewFilesView {
    pub fn cancel_posters(&self) {
        self.thumbs.posters.cancel();
    }

    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let cell = shared.prefs().active_size() as f32 * 0.75 + 8.0;
        let mut this = NewFilesView {
            motion: Default::default(),
            shared,
            folders: Vec::new(),
            ranges: Vec::new(),
            photos: Arc::new(Vec::new()),
            edits: HashMap::new(),
            items: Vec::new(),
            items_cols: 0,
            selected: HashSet::new(),
            anchor: None,
            cell,
            width: 800.0,
            thumbs: ThumbCache::default(),
            list: ListState::new(0, ListAlignment::Top, px(400.0)),
            acc: Vec::new(),
            video_rows: Vec::new(),
            keep: HashSet::new(),
            loading: false,
            generation: 0,
            max_age_changed: false,
        };
        this.reload(cx);
        this
    }

    /// Query the groups again in the background. Keep the selection.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.max_age_changed = true;
            return;
        }
        self.loading = true;
        self.generation += 1;
        let generation = self.generation;
        let lib = self.shared.lib.clone();
        let max_age = self.shared.prefs().new_max_age_secs();
        let work = cx.background_executor().spawn(async move {
            let groups = lib.new_photos_grouped(max_age).unwrap_or_else(|e| {
                log::warn!("new files query failed: {e}");
                Vec::new()
            });
            let ids: Vec<i64> = groups.iter().flat_map(|(_, p)| p.iter().map(|p| p.id)).collect();
            let edits = lib.photo_edits_for_photos(&ids).unwrap_or_default();
            (groups, edits)
        });
        cx.spawn(async move |this, cx| {
            let (groups, edits) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                if this.generation == generation {
                    this.apply(groups, edits);
                }
                if std::mem::take(&mut this.max_age_changed) {
                    this.reload(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, groups: Vec<(Folder, Vec<Photo>)>, edits: HashMap<i64, PhotoEdit>) {
        let old: HashMap<i64, String> = self.photos.iter().map(|p| (p.id, p.hash.clone())).collect();
        let mut flat = Vec::new();
        self.folders.clear();
        self.ranges.clear();
        for (f, ps) in groups {
            self.ranges.push((flat.len(), flat.len() + ps.len()));
            self.folders.push(f);
            flat.extend(ps);
        }
        let ids: HashSet<i64> = flat.iter().map(|p| p.id).collect();
        self.selected.retain(|id| ids.contains(id));
        for p in &flat {
            if old.get(&p.id).is_some_and(|h| *h != p.hash) {
                self.thumbs.forget(p.id);
            }
        }
        self.photos = Arc::new(flat);
        self.edits = edits;
        self.items_cols = 0;
    }

    fn columns(&self) -> usize {
        (((self.width - 16.0) / self.cell).floor() as usize).max(1)
    }

    fn rebuild_items(&mut self, cols: usize) {
        self.items.clear();
        for (fi, &(s, e)) in self.ranges.iter().enumerate() {
            self.items.push(Item::Header(fi));
            let mut i = s;
            while i < e {
                let j = (i + cols).min(e);
                self.items.push(Item::Row(i, j));
                i = j;
            }
        }
        self.items_cols = cols;
        self.list.reset(self.items.len());
    }

    pub fn selected_photos(&self) -> Vec<Photo> {
        self.photos.iter().filter(|p| self.selected.contains(&p.id)).cloned().collect()
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(NewFilesEvent::SelectionChanged(self.selected_photos()));
        cx.notify();
    }

    fn click(&mut self, ix: usize, ev: &ClickEvent, cx: &mut Context<Self>) {
        let Some(p) = self.photos.get(ix) else { return };
        let id = p.id;
        let m = ev.modifiers();
        if ev.click_count() >= 2 {
            cx.emit(NewFilesEvent::Open((*self.photos).clone(), ix));
            return;
        }
        if m.shift {
            let a = self.anchor.unwrap_or(ix);
            if !m.control {
                self.selected.clear();
            }
            for i in a.min(ix)..=a.max(ix) {
                self.selected.insert(self.photos[i].id);
            }
        } else if m.control {
            if !self.selected.insert(id) {
                self.selected.remove(&id);
            }
            self.anchor = Some(ix);
        } else {
            self.selected.clear();
            self.selected.insert(id);
            self.anchor = Some(ix);
        }
        self.changed(cx);
    }

    fn request(&self, ix: usize) -> Request {
        let p = &self.photos[ix];
        Request {
            id: p.id,
            hash: p.hash.clone(),
            path: p.path.clone().into(),
            rotation: p.orientation,
            edit: self.edits.get(&p.id).cloned().unwrap_or_default(),
            lib: None,
        }
    }

    fn render_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.items.get(ix).copied() else {
            return div().into_any_element();
        };
        match item {
            Item::Header(fi) => {
                let f = &self.folders[fi];
                let (s, e) = self.ranges[fi];
                div()
                    .h(px(HEADER_H))
                    .px_2()
                    .pt_2()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .text_color(rgb(0xdddddd))
                            .child(div().font_weight(FontWeight::BOLD).child(f.name.clone()))
                            .child(div().text_color(rgb(0x888888)).child(format!("({})", e - s))),
                    )
                    .child(div().text_xs().text_color(rgb(0x888888)).child(f.path.clone()))
                    .into_any_element()
            }
            Item::Row(s, e) => {
                for i in s..e {
                    let id = self.photos[i].id;
                    self.keep.insert(id);
                    self.thumbs.touch(id);
                    if self.photos[i].is_video {
                        self.video_rows.push(i);
                    } else if self.thumbs.needs(id) {
                        let r = self.request(i);
                        self.acc.push(r);
                    }
                }
                self.thumbs.set_wanted(self.acc.clone());
                let keep = self.keep.clone();
                self.thumbs.evict(&keep, window, cx);
                thumbs::pump(self, cx);

                let cell = px(self.cell);
                let mut r = div().flex().flex_row().h(cell).px_2();
                for i in s..e {
                    let p = &self.photos[i];
                    let sel = self.selected.contains(&p.id);
                    let mut inner = div()
                        .size_full()
                        .rounded_md()
                        .overflow_hidden()
                        .bg(rgb(0x26262b))
                        .border_2()
                        .border_color(if sel { rgb(0x4a90e2) } else { rgb(0x1c1c1f) });
                    if p.is_video {
                        if let Some(image) = self.thumbs.posters.get(p, &self.shared.videos) {
                            inner = inner.child(img(image).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Contain));
                        } else {
                            inner = inner.child(crate::video_thumbs::placeholder());
                        }
                    } else if let Some(image) = self.thumbs.get(p.id) {
                        inner = inner.child(img(image.clone()).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Cover));
                    }
                    r = r.child(
                        div()
                            .id(("nf-cell", i))
                            .size(cell)
                            .p(px(3.0))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| this.click(i, ev, cx)))
                            .child(inner),
                    );
                }
                r.into_any_element()
            }
        }
    }
}

impl Render for NewFilesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cols = self.columns();
        if cols != self.items_cols {
            self.rebuild_items(cols);
        }
        self.acc.clear();
        self.video_rows.clear();
        // The list can request rows in either order. Submit the complete viewport once.
        cx.spawn(async move |this, cx| {
            let _ = this.update(cx, |this, cx| {
                let videos = this.video_rows.iter().filter_map(|i| this.photos.get(*i));
                this.thumbs.posters.request(videos, &this.shared.videos, cx);
            });
        }).detach();
        self.keep.clear();
        let body = if self.photos.is_empty() {
            let msg = if self.loading {
                "Loading…"
            } else {
                "No new files. Files added after the first scan appear here."
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(0x777777))
                .child(msg)
                .into_any_element()
        } else {
            let view = cx.entity();
            div()
                .size_full()
                .relative()
                .child(
                    list(self.list.clone(), move |ix, window, cx| {
                        view.update(cx, |this, cx| this.render_item(ix, window, cx))
                    })
                    .size_full(),
                )
                .child(crate::smoothscroll::layer(&self.motion, &self.list))
                .child(gpui_kit::component::scroll::Scrollbar::vertical(&self.list))
                .into_any_element()
        };
        div().id("newfiles-root").size_full().child(body)
    }
}
