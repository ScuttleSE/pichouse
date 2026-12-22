//! The Faces view: browse detected people and unnamed face groups.
//!
//! The view shows sub-groups and named people in the "Identified" section and
//! unnamed clusters in the "Unidentified" section. One click selects a tile
//! (Shift selects a range). Two clicks open it. A right-click opens the tile
//! menu. The view is scoped by a person group (`show_group`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::{FaceGroup, FaceThumbs, Library};
use pichouse::prefs::{
    KEY_FACES_IDENTIFIED_COLLAPSED, KEY_FACES_UNNAMED_COLLAPSED, KEY_FACES_UNNAMED_SORT,
};

use crate::groupsort::{
    load_collapsed, load_sort, save_collapsed, save_sort, section_header, section_visible,
    sort_groups, sort_menu, tile_flow, GroupSort,
};
use crate::thumbs::to_render_image;

/// The noise cluster id from HDBSCAN. Shown to the user as "Unclear".
const NOISE_CLUSTER_ID: i64 = -1;
/// The most crop loads that run at the same time.
const MAX_CROP_JOBS: usize = 6;
/// The cells of a folder mosaic.
const MOSAIC_CELLS: usize = 9;

pub enum FacesViewEvent {
    OpenPerson(i64, String),
    OpenCluster(i64, String),
    LibraryChanged,
    Status(String),
}

impl EventEmitter<FacesViewEvent> for FacesView {}

/// A stable key for one tile.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TileKey {
    Named(i64),
    Cluster(i64),
    /// A sub-group tile. It opens that group. It is never selectable.
    Group(i64),
}

#[derive(Clone)]
struct Tile {
    key: TileKey,
    name: String,
    count: i64,
    /// Named and cluster tiles hold one face. A group tile holds up to nine.
    faces: Vec<i64>,
}

struct Snapshot {
    scope: i64,
    parent: i64,
    title: String,
    top: Vec<Tile>,
    clusters: Vec<Tile>,
    sort: GroupSort,
    identified_collapsed: bool,
    unnamed_collapsed: bool,
}

pub struct FacesView {
    motion: crate::smoothscroll::MotionRef,
    alt: crate::altpreview::AltPreview,
    scroll: ScrollHandle,
    shared: Arc<crate::Shared>,
    scope: i64,
    parent: i64,
    title: String,
    tile_px: f32,
    /// The sub-group and named tiles, in display order.
    top: Vec<Tile>,
    /// The unnamed tiles, in display order. The noise group is last.
    clusters: Vec<Tile>,
    sort: GroupSort,
    identified_collapsed: bool,
    unnamed_collapsed: bool,
    loaded: bool,
    selected: Vec<TileKey>,
    anchor: Option<TileKey>,
    crops: HashMap<i64, Arc<RenderImage>>,
    requested: HashSet<i64>,
    in_flight: usize,
    to_drop: Vec<Arc<RenderImage>>,
    generation: u64,
    new_counts: HashMap<FaceGroup, i64>,
}

impl FacesView {
    pub fn new(shared: Arc<crate::Shared>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        let tile_px = shared.prefs().active_size().clamp(72, 320) as f32;
        Self {
            motion: Default::default(),
            shared,
            scroll: ScrollHandle::new(),
            alt: Default::default(),
            scope: 0,
            parent: 0,
            title: "People".to_string(),
            tile_px,
            top: Vec::new(),
            clusters: Vec::new(),
            sort: GroupSort::MostImages,
            identified_collapsed: false,
            unnamed_collapsed: false,
            loaded: false,
            selected: Vec::new(),
            anchor: None,
            crops: HashMap::new(),
            requested: HashSet::new(),
            in_flight: 0,
            to_drop: Vec::new(),
            generation: 0,
            new_counts: HashMap::new(),
        }
    }

    /// Show the top-level page.
    pub fn show_top(&mut self, cx: &mut Context<Self>) {
        self.scope = 0;
        self.selected.clear();
        self.anchor = None;
        self.load(true, cx);
    }

    /// Show one group's page.
    pub fn show_group(&mut self, group_id: i64, cx: &mut Context<Self>) {
        self.scope = group_id;
        self.selected.clear();
        self.anchor = None;
        self.load(true, cx);
    }

    /// Rebuild every tile and sort the unnamed groups again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(true, cx);
    }

    /// Update the tiles in place. A new group goes to the end. The order of
    /// the other tiles does not change. Safe to call during a scan.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(false, cx);
    }

    /// Set the "+N new" counts of the most recent scan.
    pub fn set_new_counts(&mut self, counts: HashMap<FaceGroup, i64>, cx: &mut Context<Self>) {
        self.new_counts = counts;
        cx.notify();
    }

    fn load(&mut self, full: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.tile_px = self.shared.prefs().active_size().clamp(72, 320) as f32;
        let lib = self.shared.lib.clone();
        let scope = self.scope;
        let task = cx
            .background_executor()
            .spawn(async move { snapshot(&lib, scope, full) });
        cx.spawn(async move |this, cx| {
            let snap = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.apply(snap, full, cx);
                }
            });
        })
        .detach();
    }

    fn apply(&mut self, snap: Snapshot, full: bool, cx: &mut Context<Self>) {
        self.scope = snap.scope;
        self.parent = snap.parent;
        self.title = snap.title;
        self.sort = snap.sort;
        self.identified_collapsed = snap.identified_collapsed;
        self.unnamed_collapsed = snap.unnamed_collapsed;
        if full || !self.loaded {
            self.top = snap.top;
            self.clusters = snap.clusters;
        } else {
            self.top = merge(&self.top, snap.top);
            self.clusters = merge(&self.clusters, snap.clusters);
        }
        self.loaded = true;
        let keys: HashSet<TileKey> = self.all_tiles().map(|t| t.key).collect();
        self.selected.retain(|k| keys.contains(k));
        if self.anchor.is_some_and(|a| !keys.contains(&a)) {
            self.anchor = None;
        }
        let needed: HashSet<i64> = self.all_tiles().flat_map(|t| t.faces.clone()).collect();
        let gone: Vec<i64> = self.crops.keys().filter(|f| !needed.contains(f)).copied().collect();
        for f in gone {
            if let Some(img) = self.crops.remove(&f) {
                self.to_drop.push(img);
            }
            self.requested.remove(&f);
        }
        cx.notify();
    }

    fn all_tiles(&self) -> impl Iterator<Item = &Tile> {
        self.top.iter().chain(self.clusters.iter())
    }

    /// The tiles that are visible and selectable, in display order.
    fn selectable_keys(&self) -> Vec<TileKey> {
        let mut v: Vec<TileKey> = Vec::new();
        if !self.identified_collapsed || self.scope != 0 {
            v.extend(self.top.iter().map(|t| t.key));
        }
        if !self.unnamed_collapsed {
            v.extend(self.clusters.iter().map(|t| t.key));
        }
        v.retain(|k| !matches!(k, TileKey::Group(_)));
        v
    }

    fn toggle_selection(&mut self, key: TileKey, cx: &mut Context<Self>) {
        if let Some(pos) = self.selected.iter().position(|k| *k == key) {
            self.selected.remove(pos);
        } else {
            self.selected.push(key);
        }
        self.anchor = Some(key);
        cx.notify();
    }

    fn select_range_to(&mut self, key: TileKey, cx: &mut Context<Self>) {
        let order = self.selectable_keys();
        let a = self.anchor.and_then(|a| order.iter().position(|k| *k == a));
        let b = order.iter().position(|k| *k == key);
        let (Some(a), Some(b)) = (a, b) else {
            self.toggle_selection(key, cx);
            return;
        };
        for k in &order[a.min(b)..=a.max(b)] {
            if !self.selected.contains(k) {
                self.selected.push(*k);
            }
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        self.anchor = None;
        cx.notify();
    }

    fn click_tile(&mut self, tile: &Tile, ev: &ClickEvent, cx: &mut Context<Self>) {
        match tile.key {
            TileKey::Group(id) => self.show_group(id, cx),
            key => {
                if ev.click_count() >= 2 {
                    self.clear_selection(cx);
                    cx.emit(match key {
                        TileKey::Named(id) => FacesViewEvent::OpenPerson(id, tile.name.clone()),
                        _ => FacesViewEvent::OpenCluster(
                            match key {
                                TileKey::Cluster(id) => id,
                                _ => 0,
                            },
                            "Unnamed person".to_string(),
                        ),
                    });
                } else if ev.modifiers().shift {
                    self.select_range_to(key, cx);
                } else {
                    self.toggle_selection(key, cx);
                }
            }
        }
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.scope != 0 {
            let parent = self.parent;
            self.show_group(parent, cx);
        }
    }

    /// Run a DB write off the UI thread. After success, reload and tell the
    /// lead. `full` selects a full reload or an update in place.
    fn run(
        &mut self,
        full: bool,
        cx: &mut Context<Self>,
        f: impl FnOnce(&Library) -> Result<(), String> + Send + 'static,
    ) {
        let lib = self.shared.lib.clone();
        let task = cx.background_executor().spawn(async move { f(&lib) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| match r {
                Ok(()) => {
                    this.load(full, cx);
                    cx.emit(FacesViewEvent::LibraryChanged);
                }
                Err(e) => cx.emit(FacesViewEvent::Status(e)),
            });
        })
        .detach();
    }

    /// Ignore every face of the given groups. The selection clears.
    fn ignore_keys(&mut self, keys: Vec<TileKey>, cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        self.selected.clear();
        self.anchor = None;
        self.run(false, cx, move |lib| {
            for key in keys {
                let r = match key {
                    TileKey::Named(id) => lib.ignore_faces(Some(id), None, None),
                    TileKey::Cluster(id) => lib.ignore_faces(None, Some(id), None),
                    TileKey::Group(_) => Ok(()),
                };
                r.map_err(|e| e.to_string())?;
            }
            Ok(())
        });
    }

    /// Start the crop loads for the tiles that need one.
    fn pump_crops(&mut self, cx: &mut Context<Self>) {
        if self.in_flight >= MAX_CROP_JOBS {
            return;
        }
        let mut faces: Vec<i64> = Vec::new();
        let top_visible = self.scope != 0 || !self.identified_collapsed;
        let groups = [(top_visible, &self.top), (!self.unnamed_collapsed, &self.clusters)];
        for (visible, tiles) in groups {
            if !visible {
                continue;
            }
            for t in tiles {
                for f in &t.faces {
                    if *f != 0 && !self.requested.contains(f) && !faces.contains(f) {
                        faces.push(*f);
                    }
                }
            }
        }
        for face in faces.into_iter().take(MAX_CROP_JOBS - self.in_flight) {
            self.requested.insert(face);
            self.in_flight += 1;
            let lib = self.shared.lib.clone();
            let task = cx
                .background_executor()
                .spawn(async move { load_crop(&lib, face) });
            cx.spawn(async move |this, cx| {
                let img = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.in_flight = this.in_flight.saturating_sub(1);
                    if let Some(img) = img {
                        if this.requested.contains(&face) {
                            this.crops.insert(face, img);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn label(&self, t: &Tile) -> String {
        let group = match t.key {
            TileKey::Named(id) => FaceGroup::Person(id),
            TileKey::Cluster(id) => FaceGroup::Cluster(id),
            TileKey::Group(_) => return format!("{} ({})", t.name, t.count),
        };
        match self.new_counts.get(&group).copied().unwrap_or(0) {
            n if n > 0 => format!("{} ({}) +{n} new", t.name, t.count),
            _ => format!("{} ({})", t.name, t.count),
        }
    }

    fn face_image(&self, face: i64, size: f32) -> AnyElement {
        let base = div()
            .size(px(size))
            .flex_none()
            .overflow_hidden()
            .bg(rgb(0x2c2c33));
        match self.crops.get(&face) {
            Some(image) => base
                .child(
                    img(image.clone())
                        .size(px(size))
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element(),
            None => base.into_any_element(),
        }
    }

    fn render_tile(&self, t: &Tile, cx: &mut Context<Self>) -> AnyElement {
        let size = self.tile_px;
        let selected = self.selected.contains(&t.key);
        let id = match t.key {
            TileKey::Named(i) => format!("tile-p-{i}"),
            TileKey::Cluster(i) => format!("tile-c-{i}"),
            TileKey::Group(i) => format!("tile-g-{i}"),
        };
        let picture: AnyElement = match t.key {
            TileKey::Group(_) if t.faces.is_empty() => div()
                .size(px(size))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x2c2c33))
                .text_color(rgb(0x888888))
                .child("📁")
                .into_any_element(),
            TileKey::Group(_) => {
                // Three explicit rows of three cells. No wrap, so rounding
                // cannot push a cell to a new row.
                let cell = (size / 3.0).floor();
                let mut grid = div().size(px(size)).flex_none().overflow_hidden().flex().flex_col();
                for r in 0..3 {
                    let mut row = div().flex().flex_row().flex_none();
                    for c in 0..3 {
                        row = row.child(match t.faces.get(r * 3 + c) {
                            Some(f) => self.face_image(*f, cell),
                            None => div().size(px(cell)).flex_none().into_any_element(),
                        });
                    }
                    grid = grid.child(row);
                }
                grid.into_any_element()
            }
            _ => match alt_src(t.key).and_then(|src| self.alt.image_for(&src)) {
                Some(image) => alt_image(image, size),
                None => self.face_image(t.faces.first().copied().unwrap_or(0), size),
            },
        };
        let named = !matches!(t.key, TileKey::Cluster(_));
        let tile = t.clone();
        let el = div()
            .id(SharedString::from(id))
            .w(px(size + 12.0))
            .flex()
            .flex_col()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_md()
            .cursor_pointer()
            .bg(if selected { rgb(0x2f4f7f) } else { rgb(0x1c1c1f) })
            .hover(|s| if selected { s } else { s.bg(rgb(0x2c2c33)) })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| this.click_tile(&tile, ev, cx)))
            .child(picture)
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_sm()
                    .text_color(if named { rgb(0xdddddd) } else { rgb(0x888888) })
                    .child(self.label(t)),
            );
        let Some(src) = alt_src(t.key) else {
            return el.into_any_element();
        };
        let el = el.on_hover(cx.listener(move |this, on: &bool, window, cx| {
            crate::altpreview::hover(this, src.clone(), *on, window, cx)
        }));
        let me = cx.entity().downgrade();
        let key = t.key;
        let name = t.name.clone();
        el.context_menu(move |menu, window, cx| {
            tile_menu(me.clone(), key, name.clone(), menu, window, cx)
        })
        .into_any_element()
    }
}

/// Keep the old order of the surviving tiles. New tiles go to the end.
fn merge(old: &[Tile], new: Vec<Tile>) -> Vec<Tile> {
    let mut by_key: HashMap<TileKey, Tile> = new.iter().map(|t| (t.key, t.clone())).collect();
    let mut out: Vec<Tile> = Vec::new();
    for o in old {
        if let Some(t) = by_key.remove(&o.key) {
            // A changed face list shows the new crop at the same place.
            out.push(t);
        }
    }
    for t in new {
        if by_key.contains_key(&t.key) {
            out.push(t);
        }
    }
    out
}

/// Read every tile of a scope. Runs off the UI thread.
fn snapshot(lib: &Library, scope: i64, sorted: bool) -> Snapshot {
    let all_groups = lib.person_groups().unwrap_or_default();
    let here = all_groups.iter().find(|g| g.id == scope);
    let title = here.map(|g| g.name.clone()).unwrap_or_else(|| "People".to_string());
    let parent = here.map(|g| g.parent_id).unwrap_or(0);
    let members = lib.person_group_members().unwrap_or_default();
    let all_people = lib.persons().unwrap_or_default();
    let reps = lib.representative_faces(false).unwrap_or_default();
    let sort = load_sort(lib, KEY_FACES_UNNAMED_SORT);

    let mut top: Vec<Tile> = Vec::new();
    for g in all_groups.iter().filter(|g| g.parent_id == scope) {
        let count = members.get(&g.id).map(|m| m.len() as i64).unwrap_or(0);
        top.push(Tile {
            key: TileKey::Group(g.id),
            name: g.name.clone(),
            count,
            faces: group_faces(lib, g.id, &reps),
        });
    }
    let people: Vec<_> = if scope == 0 {
        let grouped: HashSet<i64> = members.values().flatten().copied().collect();
        all_people.into_iter().filter(|(p, _)| !grouped.contains(&p.id)).collect()
    } else {
        let ids = members.get(&scope).cloned().unwrap_or_default();
        all_people.into_iter().filter(|(p, _)| ids.contains(&p.id)).collect()
    };
    for (p, count) in people {
        top.push(Tile {
            key: TileKey::Named(p.id),
            name: p.name,
            count,
            faces: vec![reps.get(&p.id).copied().unwrap_or(0)],
        });
    }

    let mut clusters: Vec<Tile> = Vec::new();
    if scope == 0 {
        let raw = lib.unnamed_clusters().unwrap_or_default();
        let ordered = if sorted {
            let info = match sort {
                GroupSort::MostImages | GroupSort::FewestImages => Vec::new(),
                GroupSort::Newest | GroupSort::Oldest => {
                    lib.unnamed_group_info(false, false).unwrap_or_default()
                }
                GroupSort::Similar => lib.unnamed_group_info(false, true).unwrap_or_default(),
            };
            sort_groups(raw, &info, sort)
        } else {
            raw
        };
        let creps = lib.cluster_representative_faces(false).unwrap_or_default();
        for (id, count) in ordered {
            clusters.push(Tile {
                key: TileKey::Cluster(id),
                name: if id == NOISE_CLUSTER_ID { "Unclear" } else { "Unnamed" }.to_string(),
                count,
                faces: vec![creps.get(&id).copied().unwrap_or(0)],
            });
        }
    }
    Snapshot {
        scope,
        parent,
        title,
        top,
        clusters,
        sort,
        identified_collapsed: load_collapsed(lib, KEY_FACES_IDENTIFIED_COLLAPSED),
        unnamed_collapsed: load_collapsed(lib, KEY_FACES_UNNAMED_COLLAPSED),
    }
}

/// The mosaic faces of a group: one face of each person first, then others.
fn group_faces(lib: &Library, group_id: i64, all_reps: &HashMap<i64, i64>) -> Vec<i64> {
    let owners = lib.persons_under_group(group_id).unwrap_or_default();
    let pool = lib.faces_of_persons(&owners).unwrap_or_default();
    let mut out: Vec<i64> = Vec::new();
    for o in &owners {
        if out.len() >= MOSAIC_CELLS {
            break;
        }
        let rep = all_reps
            .get(o)
            .copied()
            .filter(|f| *f != 0)
            .or_else(|| pool.iter().find(|(p, _)| p == o).map(|(_, f)| *f));
        if let Some(f) = rep {
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    for (_, f) in &pool {
        if out.len() >= MOSAIC_CELLS {
            break;
        }
        if !out.contains(f) {
            out.push(*f);
        }
    }
    out
}

/// The cached crop of a face, or a fresh render that is cached.
fn load_crop(lib: &Library, face_id: i64) -> Option<Arc<RenderImage>> {
    let ft = FaceThumbs::open().ok();
    let cached = ft.as_ref().and_then(|ft| ft.get(face_id).ok().flatten());
    let jpeg = match cached {
        Some(j) => j,
        None => {
            let face = lib.face_by_id(face_id).ok().flatten()?;
            let photo = lib.photo_by_id(face.photo_id).ok().flatten()?;
            let j = pichouse::thumb::render_face_crop(
                std::path::Path::new(&photo.path),
                photo.orientation,
                (face.bbox_x, face.bbox_y, face.bbox_w, face.bbox_h),
                320,
            )
            .ok()?;
            if let Some(ft) = &ft {
                let _ = ft.put(face_id, &j);
            }
            j
        }
    };
    let rgba = image::load_from_memory(&jpeg).ok()?.into_rgba8();
    Some(to_render_image(rgba))
}

/// The right-click menu of one tile.
fn tile_menu(
    me: WeakEntity<FacesView>,
    key: TileKey,
    name: String,
    menu: PopupMenu,
    _window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let mut menu = menu;
    let n_sel = me.upgrade().map(|e| e.read(cx).selected.len()).unwrap_or(0);
    match key {
        TileKey::Named(id) => {
            let m = me.clone();
            let initial = name.clone();
            menu = menu.item(PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
                let m = m.clone();
                crate::sidebar_dialogs::input_dialog(
                    window,
                    cx,
                    "Rename Person",
                    "Rename",
                    initial.clone(),
                    std::rc::Rc::new(move |new_name, cx| {
                        let _ = m.update(cx, |v, cx| {
                            v.run(true, cx, move |lib| {
                                lib.rename_person(id, &new_name).map_err(|e| e.to_string())
                            })
                        });
                    }),
                );
            }));
            let m = me.clone();
            menu = menu.item(
                PopupMenuItem::new("Clear name (make unnamed)").on_click(move |_, _, cx| {
                    let _ = m.update(cx, |v, cx| {
                        v.run(true, cx, move |lib| lib.unname_person(id).map_err(|e| e.to_string()))
                    });
                }),
            );
            let m = me.clone();
            menu = menu.item(PopupMenuItem::new("Delete person").on_click(move |_, _, cx| {
                let _ = m.update(cx, |v, cx| {
                    v.run(true, cx, move |lib| lib.delete_person(id).map_err(|e| e.to_string()))
                });
            }));
        }
        TileKey::Cluster(id) => {
            let m = me.clone();
            menu = menu.item(PopupMenuItem::new("Name this group…").on_click(move |_, window, cx| {
                let Some(view) = m.upgrade() else { return };
                let (shared, selected) = {
                    let v = view.read(cx);
                    (v.shared.clone(), v.selected.clone())
                };
                let mut ids: Vec<i64> = selected
                    .iter()
                    .filter_map(|k| match k {
                        TileKey::Cluster(c) => Some(*c),
                        _ => None,
                    })
                    .collect();
                if !ids.contains(&id) {
                    ids = vec![id];
                }
                let m = m.clone();
                crate::people::name_cluster_dialog(
                    shared,
                    ids,
                    move |_, cx| {
                        let _ = m.update(cx, |v, cx| {
                            v.clear_selection(cx);
                            v.load(true, cx);
                            cx.emit(FacesViewEvent::LibraryChanged);
                        });
                    },
                    window,
                    cx,
                );
            }));
        }
        TileKey::Group(_) => return menu,
    }
    let label = if n_sel > 1 { "Ignore selected" } else { "Ignore this group" };
    let m = me.clone();
    menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
        let _ = m.update(cx, |v, cx| {
            let keys = if v.selected.contains(&key) { v.selected.clone() } else { vec![key] };
            v.ignore_keys(keys, cx);
        });
    }))
}

impl Render for FacesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for img in self.to_drop.drain(..) {
            cx.drop_image(img, Some(window));
        }
        self.pump_crops(cx);

        let n_sel = self.selected.len();
        let me = cx.entity().downgrade();

        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(36.0))
            .px_2();
        if self.scope != 0 {
            bar = bar.child(
                Button::new("faces-back")
                    .small()
                    .outline()
                    .label("←")
                    .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
            );
        }
        bar = bar.child(
            div()
                .flex_1()
                .text_lg()
                .font_weight(FontWeight::BOLD)
                .text_color(rgb(0xdddddd))
                .child(self.title.clone()),
        );
        if n_sel > 0 {
            let word = if n_sel == 1 { "group" } else { "groups" };
            bar = bar
                .child(div().text_color(rgb(0x888888)).child(format!("{n_sel} {word} selected")))
                .child(
                    Button::new("faces-ignore-sel")
                        .small()
                        .outline()
                        .label("Ignore selected")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let keys = this.selected.clone();
                            this.ignore_keys(keys, cx);
                        })),
                )
                .child(
                    Button::new("faces-clear-sel")
                        .small()
                        .outline()
                        .label("Clear selection")
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                );
        }

        let mut body = div().flex().flex_col().child(bar);
        if self.loaded && self.top.is_empty() && self.clusters.is_empty() {
            body = body.child(
                div()
                    .mt_4()
                    .mx_3()
                    .text_color(rgb(0x888888))
                    .child("No faces yet. Turn on face detection in Settings → Faces, then scan."),
            );
        }

        let show_ident_header = self.scope == 0;
        let n_top = self.top.len();
        let toggle_me = me.clone();
        let header = section_header(
            "faces-identified",
            "Identified",
            n_top,
            show_ident_header,
            self.identified_collapsed,
            None,
            move |collapsed, _, cx| {
                let _ = toggle_me.update(cx, |v, cx| {
                    v.identified_collapsed = collapsed;
                    let lib = v.shared.lib.clone();
                    cx.background_executor()
                        .spawn(async move {
                            save_collapsed(&lib, KEY_FACES_IDENTIFIED_COLLAPSED, collapsed)
                        })
                        .detach();
                    cx.notify();
                });
            },
        );
        body = body.children(header);
        if section_visible(n_top, show_ident_header, self.identified_collapsed) {
            let tiles: Vec<AnyElement> = self.top.iter().map(|t| self.render_tile(t, cx)).collect();
            body = body.child(tile_flow().children(tiles));
        }

        let n_cl = self.clusters.len();
        let sort_me = me.clone();
        let toggle_me = me.clone();
        let trailing = sort_menu(self.sort, move |s, _, cx| {
            let _ = sort_me.update(cx, |v, cx| {
                v.sort = s;
                let lib = v.shared.lib.clone();
                cx.background_executor()
                    .spawn(async move { save_sort(&lib, KEY_FACES_UNNAMED_SORT, s) })
                    .detach();
                v.load(true, cx);
            });
        });
        let header = section_header(
            "faces-unidentified",
            "Unidentified",
            n_cl,
            true,
            self.unnamed_collapsed,
            Some(trailing),
            move |collapsed, _, cx| {
                let _ = toggle_me.update(cx, |v, cx| {
                    v.unnamed_collapsed = collapsed;
                    let lib = v.shared.lib.clone();
                    cx.background_executor()
                        .spawn(async move {
                            save_collapsed(&lib, KEY_FACES_UNNAMED_COLLAPSED, collapsed)
                        })
                        .detach();
                    cx.notify();
                });
            },
        );
        body = body.children(header);
        if section_visible(n_cl, true, self.unnamed_collapsed) {
            let tiles: Vec<AnyElement> =
                self.clusters.iter().map(|t| self.render_tile(t, cx)).collect();
            body = body.child(tile_flow().children(tiles));
        }

        div()
            .size_full()
            .relative()
            .bg(rgb(0x1c1c1f))
            .child(div().id("faces-view").size_full().overflow_y_scroll().track_scroll(&self.scroll).child(body))
            .child(crate::smoothscroll::layer(&self.motion, &self.scroll))
                .child(gpui_kit::component::scroll::Scrollbar::vertical(&self.scroll))
    }
}

impl crate::altpreview::HasAlt for FacesView {
    fn alt(&mut self) -> &mut crate::altpreview::AltPreview {
        &mut self.alt
    }
    fn alt_shared(&self) -> Arc<crate::Shared> {
        self.shared.clone()
    }
}

/// The preview image in a tile, fitted in a square of `size` pixels.
fn alt_image(image: Arc<RenderImage>, size: f32) -> AnyElement {
    div()
        .size(px(size))
        .flex_none()
        .relative()
        .bg(rgb(0x111114))
        .child(img(image).absolute().inset_0().size_full().object_fit(ObjectFit::Contain))
        .into_any_element()
}

/// The grid source of a tile's photos. A group tile has none.
fn alt_src(key: TileKey) -> Option<crate::grid::Source> {
    match key {
        TileKey::Named(id) => Some(crate::grid::Source::Person(id)),
        TileKey::Cluster(id) => Some(crate::grid::Source::Cluster(id)),
        TileKey::Group(_) => None,
    }
}
