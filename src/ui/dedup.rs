//! The duplicate finder: scope dialog, background scan, and the results view.
//! A worker thread backfills missing hashes and groups the photos. The view
//! shows the groups. A click on a cell marks or unmarks it for deletion.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::Disableable;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::dedup::DupGroup;
use pichouse::model::{Album, Photo, PhotoEdit};

use crate::thumbs::{self, HasThumbs, Request, ThumbCache};
use crate::Shared;

const CELL: f32 = 150.0;
const MAX_THRESHOLD: f32 = 16.0;
const DEFAULT_THRESHOLD: f32 = 6.0;
const PHASH_BATCH: usize = 256;

pub enum DedupEvent {
    /// Text for the main status bar.
    Status(String),
    /// The DB changed (photos deleted). The lead reloads the sidebar and grid.
    LibraryChanged,
    /// Close the results view.
    Close,
    /// Results are ready. The lead shows the view.
    Show,
}

enum Msg {
    Status(String),
    Done(Vec<DupGroup>, HashMap<i64, PhotoEdit>),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Library,
    Folder,
    Albums,
}

pub struct DedupView {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    cancel: Arc<AtomicBool>,
    running: bool,
    label: String,
    groups: Vec<DupGroup>,
    edits: HashMap<i64, PhotoEdit>,
    marked: HashSet<i64>,
    title: String,
    pub width: f32,
    thumbs: ThumbCache,
    list: ListState,
    acc: Vec<Request>,
    keep: HashSet<i64>,
    motion: crate::smoothscroll::MotionRef,
    // Scope dialog state.
    scope: Scope,
    current_folder: Option<i64>,
    albums: Vec<Album>,
    album_checked: HashSet<i64>,
    threshold: u32,
    slider: Option<Entity<SliderState>>,
    _slider_sub: Option<Subscription>,
    _reader: Task<()>,
}

impl EventEmitter<DedupEvent> for DedupView {}

impl HasThumbs for DedupView {
    fn thumbs(&mut self) -> &mut ThumbCache {
        &mut self.thumbs
    }
    fn generator(&self) -> Arc<pichouse::thumb::Generator> {
        self.shared.gen.clone()
    }
}

impl DedupView {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        DedupView {
            shared,
            tx,
            cancel: Arc::new(AtomicBool::new(false)),
            running: false,
            label: String::new(),
            groups: Vec::new(),
            edits: HashMap::new(),
            marked: HashSet::new(),
            title: String::new(),
            width: 800.0,
            thumbs: ThumbCache::default(),
            list: ListState::new(0, ListAlignment::Top, px(400.0)),
            acc: Vec::new(),
            keep: HashSet::new(),
            motion: Default::default(),
            scope: Scope::Library,
            current_folder: None,
            albums: Vec::new(),
            album_checked: HashSet::new(),
            threshold: DEFAULT_THRESHOLD as u32,
            slider: None,
            _slider_sub: None,
            _reader: reader,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }


    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Status(s) => cx.emit(DedupEvent::Status(s)),
            Msg::Failed(e) => {
                self.running = false;
                cx.emit(DedupEvent::Status(e));
            }
            Msg::Done(groups, edits) => {
                self.running = false;
                if self.cancel.load(Ordering::Relaxed) {
                    cx.emit(DedupEvent::Status("Duplicate scan cancelled.".into()));
                } else if groups.is_empty() {
                    cx.emit(DedupEvent::Status("No duplicates found.".into()));
                } else {
                    self.marked = groups
                        .iter()
                        .flat_map(|g| g.photos.iter().filter(|p| p.id != g.keep_id).map(|p| p.id))
                        .collect();
                    self.title = format!(
                        "Duplicates in {} — {} groups, {} marked",
                        self.label,
                        groups.len(),
                        self.marked.len()
                    );
                    self.groups = groups;
                    self.edits = edits;
                    self.list.reset(self.groups.len());
                    cx.emit(DedupEvent::Status(self.title.clone()));
                    cx.emit(DedupEvent::Show);
                }
                cx.notify();
            }
        }
    }

    /// Run the scan over the photos of `folder_ids`. `threshold` is the largest
    /// Hamming distance of the 64-bit hash.
    pub fn find(&mut self, folder_ids: Vec<i64>, label: String, threshold: u32, cx: &mut Context<Self>) {
        if self.running {
            cx.emit(DedupEvent::Status("A duplicate scan is already running.".into()));
            return;
        }
        if folder_ids.is_empty() {
            cx.emit(DedupEvent::Status("No folders in the chosen scope.".into()));
            return;
        }
        self.running = true;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.label = label.clone();
        let cancel = self.cancel.clone();
        let tx = self.tx.clone();
        let lib = self.shared.lib.clone();
        cx.emit(DedupEvent::Status(format!("Finding duplicates in {label}…")));
        std::thread::spawn(move || {
            let mut photos = match lib.photos_in_folders(&folder_ids) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send_blocking(Msg::Failed(e.to_string()));
                    return;
                }
            };
            if photos.len() < 2 {
                let _ = tx.send_blocking(Msg::Failed("Not enough photos to compare.".into()));
                return;
            }
            let banned = lib.banned_dup_pairs().unwrap_or_default();
            let need: Vec<usize> = photos
                .iter()
                .enumerate()
                .filter(|(_, p)| p.phash == 0)
                .map(|(i, _)| i)
                .collect();
            let total = need.len();
            let mut pending: Vec<(i64, u64)> = Vec::with_capacity(PHASH_BATCH);
            for (done, &i) in need.iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    let _ = lib.set_photo_phashes(&pending);
                    let _ = tx.send_blocking(Msg::Done(Vec::new(), HashMap::new()));
                    return;
                }
                let p = &photos[i];
                let ph = pichouse::phash::dhash_file(std::path::Path::new(&p.path), p.orientation);
                if ph != 0 {
                    pending.push((p.id, ph));
                    photos[i].phash = ph;
                    if pending.len() >= PHASH_BATCH {
                        let _ = lib.set_photo_phashes(&pending);
                        pending.clear();
                    }
                }
                if done % 16 == 0 {
                    let _ = tx.send_blocking(Msg::Status(format!("Hashing {}/{}…", done + 1, total)));
                }
            }
            let _ = lib.set_photo_phashes(&pending);
            let _ = tx.send_blocking(Msg::Status("Comparing…".into()));
            let groups = pichouse::dedup::find_duplicates(&photos, threshold, &banned, &cancel);
            let ids: Vec<i64> = groups.iter().flat_map(|g| g.photos.iter().map(|p| p.id)).collect();
            let edits = lib.photo_edits_for_photos(&ids).unwrap_or_default();
            let _ = tx.send_blocking(Msg::Done(groups, edits));
        });
        cx.notify();
    }

    /// Open the scope dialog. `current_folder` is the folder the grid shows.
    pub fn open_dialog(&mut self, current_folder: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            cx.emit(DedupEvent::Status("A duplicate scan is already running.".into()));
            return;
        }
        self.current_folder = current_folder;
        self.albums = self.shared.lib.albums().unwrap_or_default();
        self.album_checked.clear();
        self.scope = Scope::Library;
        let st = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(MAX_THRESHOLD)
                .step(1.0)
                .default_value(self.threshold as f32)
        });
        self._slider_sub = Some(cx.subscribe_in(&st, window, |this, _, e: &SliderEvent, _w, cx| {
            let SliderEvent::Change(v) = e else { return };
            this.threshold = (v.start() + 0.5) as u32;
            cx.notify();
        }));
        self.slider = Some(st);

        let view = cx.entity();
        window.open_dialog(cx, move |dialog, _window, cx| {
            let this = view.read(cx);
            let slider = this.slider.clone();
            let scope = this.scope;
            let has_folder = this.current_folder.is_some();
            let threshold = this.threshold;
            let radio = |id: &'static str, label: &'static str, which: Scope, enabled: bool| {
                let view = view.clone();
                Checkbox::new(id)
                    .label(label)
                    .checked(scope == which)
                    .disabled(!enabled)
                    .on_click(move |_, _, cx| {
                        view.update(cx, |t, cx| {
                            t.scope = which;
                            cx.notify();
                        });
                    })
            };
            let mut albums = div().id("dedup-albums").flex().flex_col().gap_1().pl_4().max_h(px(160.0)).overflow_y_scroll();
            if scope == Scope::Albums {
                for a in &this.albums {
                    let aid = a.id;
                    let view = view.clone();
                    albums = albums.child(
                        Checkbox::new(("dedup-album", aid as usize))
                            .label(a.name.clone())
                            .checked(this.album_checked.contains(&aid))
                            .on_click(move |_, _, cx| {
                                view.update(cx, |t, cx| {
                                    if !t.album_checked.remove(&aid) {
                                        t.album_checked.insert(aid);
                                    }
                                    cx.notify();
                                });
                            }),
                    );
                }
            }
            let go = {
                let view = view.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    view.update(cx, |t, cx| t.start_from_dialog(cx));
                    window.close_dialog(cx);
                }
            };
            dialog
                .title("Find Duplicates")
                .w(px(420.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_2()
                        .child(div().child(format!(
                            "Similarity: {threshold} (0 = exact, higher = looser matches)"
                        )))
                        .children(slider.map(|s| Slider::new(&s)))
                        .child(div().pt_2().child("Search scope:"))
                        .child(radio("dedup-lib", "Entire library", Scope::Library, true))
                        .child(radio("dedup-folder", "Current folder", Scope::Folder, has_folder))
                        .child(radio("dedup-albums-radio", "Selected albums", Scope::Albums, true))
                        .child(albums),
                )
                .footer(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("dedup-cancel").label("Cancel").on_click(|_, w, cx| w.close_dialog(cx)))
                        .child(Button::new("dedup-go").primary().label("Find Duplicates").on_click(go)),
                )
        });
    }

    fn start_from_dialog(&mut self, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let (ids, label): (Vec<i64>, &str) = match self.scope {
            Scope::Folder => (self.current_folder.into_iter().collect(), "current folder"),
            Scope::Albums => {
                let mut ids = Vec::new();
                for aid in &self.album_checked {
                    ids.extend(lib.folders_under_album(*aid).unwrap_or_default());
                }
                ids.sort_unstable();
                ids.dedup();
                (ids, "selected albums")
            }
            Scope::Library => (lib.folders().unwrap_or_default().into_iter().map(|f| f.id).collect(), "the library"),
        };
        let threshold = self.threshold;
        self.find(ids, label.to_string(), threshold, cx);
    }

    fn reclaim(&self) -> i64 {
        self.groups.iter().flat_map(|g| g.photos.iter()).filter(|p| self.marked.contains(&p.id)).map(|p| p.size).sum()
    }

    fn toggle(&mut self, id: i64, cx: &mut Context<Self>) {
        if !self.marked.remove(&id) {
            self.marked.insert(id);
        }
        cx.notify();
    }

    fn clear_results(&mut self) {
        self.groups.clear();
        self.marked.clear();
        self.edits.clear();
        self.list.reset(0);
    }

    fn delete_marked(&mut self, cx: &mut Context<Self>) {
        let groups: Vec<Vec<Photo>> = self.groups.iter().map(|g| g.photos.clone()).collect();
        let marked = self.marked.clone();
        let count = groups.iter().flatten().filter(|p| marked.contains(&p.id)).count();
        let lib = self.shared.lib.clone();
        cx.emit(DedupEvent::Status(format!("Deleting {count} duplicates…")));
        let work = cx.background_executor().spawn(async move {
            let (mut ok, mut failed) = (0, 0);
            let mut errors = Vec::new();
            for group in &groups {
                for (p, result) in lib.delete_duplicate_group(group, &marked) {
                    match result {
                        Ok(()) => ok += 1,
                        Err(e) => {
                            failed += 1;
                            log::warn!("delete duplicate {}: {e}", p.path);
                            if errors.len() < 3 {
                                errors.push(format!("{}: {e}", p.path));
                            }
                        }
                    }
                }
            }
            (ok, failed, errors)
        });
        cx.spawn(async move |this, cx| {
            let (ok, failed, errors) = work.await;
            let _ = this.update(cx, |this, cx| {
                let msg = if failed > 0 {
                    format!(
                        "Deleted {ok} duplicates, {failed} kept. {}. For a changed file, use \
                         \"Rescan all thumbnails\" on its folder, then find duplicates again.",
                        errors.join("; ")
                    )
                } else {
                    format!("Deleted {ok} duplicates")
                };
                this.clear_results();
                cx.emit(DedupEvent::Status(msg));
                cx.emit(DedupEvent::LibraryChanged);
                cx.emit(DedupEvent::Close);
                cx.notify();
            });
        })
        .detach();
    }

    fn ban_marked(&mut self, cx: &mut Context<Self>) {
        let mut banned = 0;
        for g in &self.groups {
            for p in &g.photos {
                if p.id != g.keep_id
                    && self.marked.contains(&p.id)
                    && self.shared.lib.ban_dup_pair(p.id, g.keep_id).is_ok()
                {
                    banned += 1;
                }
            }
        }
        self.clear_results();
        cx.emit(DedupEvent::Status(format!("Banned {banned} matches. They will not group again.")));
        cx.emit(DedupEvent::Close);
        cx.notify();
    }

    fn columns(&self) -> usize {
        (((self.width - 48.0) / CELL).floor() as usize).max(1)
    }

    fn request(&self, g: usize, i: usize) -> Request {
        let p = &self.groups[g].photos[i];
        Request {
            id: p.id,
            hash: p.hash.clone(),
            path: p.path.clone().into(),
            rotation: p.orientation,
            edit: self.edits.get(&p.id).cloned().unwrap_or_default(),
            lib: None,
        }
    }

    fn render_group(&mut self, g: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(group) = self.groups.get(g) else {
            return div().into_any_element();
        };
        let n = group.photos.len();
        let keep_id = group.keep_id;
        for i in 0..n {
            let id = self.groups[g].photos[i].id;
            self.keep.insert(id);
            self.thumbs.touch(id);
            if self.thumbs.needs(id) {
                let r = self.request(g, i);
                self.acc.push(r);
            }
        }
        self.thumbs.set_wanted(self.acc.clone());
        let keep = self.keep.clone();
        self.thumbs.evict(&keep, window, cx);
        thumbs::pump(self, cx);

        let cols = self.columns();
        let cell = px(CELL);
        let mut frame = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x303036))
            .bg(rgb(0x202024))
            .child(div().text_xs().text_color(rgb(0x888888)).child(format!("Group {} — {n} photos", g + 1)));
        let mut start = 0;
        while start < n {
            let end = (start + cols).min(n);
            let mut row = div().flex().flex_row();
            for i in start..end {
                let p = &self.groups[g].photos[i];
                let marked = self.marked.contains(&p.id);
                let id = p.id;
                let mut inner = div()
                    .relative()
                    .size_full()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(0x26262b))
                    .border_2()
                    .border_color(if marked { rgb(0xd03030) } else { rgb(0x202024) });
                if let Some(image) = self.thumbs.get(p.id) {
                    inner = inner.child(img(image.clone()).absolute().inset_0().size_full().aspect_ratio(1.0).object_fit(ObjectFit::Cover));
                }
                if marked {
                    inner = inner.child(
                        div()
                            .absolute()
                            .top_1()
                            .right_1()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(0xd03030))
                            .text_xs()
                            .text_color(rgb(0xffffff))
                            .child("delete"),
                    );
                } else if id == keep_id {
                    inner = inner.child(
                        div()
                            .absolute()
                            .top_1()
                            .right_1()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(0x2e7d32))
                            .text_xs()
                            .text_color(rgb(0xffffff))
                            .child("keep"),
                    );
                }
                row = row.child(
                    div()
                        .id(("dup-cell", id as usize))
                        .size(cell)
                        .p(px(3.0))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(id, cx)))
                        .child(inner),
                );
            }
            frame = frame.child(row);
            start = end;
        }
        div().px_2().py_1().child(frame).into_any_element()
    }
}

impl Render for DedupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.acc.clear();
        self.keep.clear();
        let has = !self.groups.is_empty();
        let label = format!(
            "Click a photo to mark it for deletion. {} marked, {} to free.",
            self.marked.len(),
            human_size(self.reclaim())
        );
        let bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(rgb(0x303036))
            .bg(rgb(0x202024))
            .child(div().flex_1().text_sm().text_color(rgb(0xdddddd)).child(label))
            .child(
                Button::new("dup-ban")
                    .label("Not duplicates")
                    .disabled(!has || self.marked.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.ban_marked(cx))),
            )
            .child(
                Button::new("dup-delete")
                    .primary()
                    .label("Delete marked")
                    .disabled(!has || self.marked.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| {
                        let text = format!(
                            "Permanently delete {} marked photos from disk?\n\nThis frees about {}.",
                            this.marked.len(),
                            human_size(this.reclaim())
                        );
                        let view = cx.entity();
                        crate::sidebar_dialogs::confirm_dialog(
                            window,
                            cx,
                            "Delete marked duplicates?",
                            text,
                            "Delete",
                            std::rc::Rc::new(move |_, cx| {
                                view.update(cx, |t, cx| t.delete_marked(cx));
                            }),
                        );
                    })),
            )
            .child(Button::new("dup-close").label("Close").on_click(cx.listener(|this, _, _, cx| {
                this.clear_results();
                cx.emit(DedupEvent::Close);
                cx.notify();
            })));

        let body = if has {
            let view = cx.entity();
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .child(
                    list(self.list.clone(), move |ix, window, cx| {
                        view.update(cx, |this, cx| this.render_group(ix, window, cx))
                    })
                    .size_full(),
                )
                .child(crate::smoothscroll::layer(&self.motion, &self.list))
                .child(gpui_kit::component::scroll::Scrollbar::vertical(&self.list))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(0x777777))
                .child(if self.running { "Scanning…" } else { "No duplicate results." })
                .into_any_element()
        };
        div()
            .id("dedup-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1c1c1f))
            .child(
                div()
                    .px_2()
                    .py_1()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0xdddddd))
                    .child(self.title.clone()),
            )
            .child(bar)
            .child(body)
    }
}

fn human_size(bytes: i64) -> String {
    let b = bytes as f64;
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
