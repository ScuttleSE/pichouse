//! The Characters view: browse named stylised characters and unnamed groups.
//!
//! One tile shows one group: a sub-group folder, a named character, or an
//! unnamed cluster. The noise cluster (-1) shows as "Unclear". The view scopes
//! to a character group when `show_group` runs. All DB work and crop decodes
//! run off the UI thread.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::component::Sizable;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::Library;
use pichouse::model::CharacterGroup;
use pichouse::prefs::{KEY_CHARS_IDENTIFIED_COLLAPSED, KEY_CHARS_UNNAMED_COLLAPSED};

use crate::groupsort::{
    load_collapsed, load_sort, save_collapsed, save_sort, section_header, section_visible, sort_groups,
    sort_menu, tile_flow, GroupSort, CHARS_SORT_KEY,
};
use crate::sidebar_dialogs::input_dialog;
use crate::thumbs::to_render_image;
use crate::Shared;

const NOISE_CLUSTER_ID: i64 = -1;
const MAX_CROPS_IN_FLIGHT: usize = 4;
const MOSAIC_CELLS: usize = 9;

pub enum CharactersViewEvent {
    OpenCharacter(i64, String),
    OpenStyleCluster(i64, String),
    LibraryChanged,
    Status(String),
}

/// A stable key for one tile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TileKey {
    Named(i64),
    Cluster(i64),
    Group(i64),
}

#[derive(Clone)]
struct Tile {
    key: TileKey,
    name: String,
    count: i64,
    faces: Vec<i64>,
}

/// The result of one background load.
struct Loaded {
    scope: i64,
    groups: Vec<CharacterGroup>,
    top: Vec<Tile>,
    clusters: Vec<Tile>,
    sort: GroupSort,
    ident_collapsed: bool,
    unnamed_collapsed: bool,
    full: bool,
}

pub struct CharactersView {
    motion: crate::smoothscroll::MotionRef,
    alt: crate::altpreview::AltPreview,
    scroll: ScrollHandle,
    shared: Arc<Shared>,
    scope: i64,
    groups: Vec<CharacterGroup>,
    /// Sub-group and named tiles.
    top: Vec<Tile>,
    /// Unnamed cluster tiles.
    clusters: Vec<Tile>,
    sort: GroupSort,
    ident_collapsed: bool,
    unnamed_collapsed: bool,
    selected: Vec<TileKey>,
    anchor: Option<TileKey>,
    loaded_once: bool,
    load_gen: u64,
    tile_px: f32,
    crops: HashMap<i64, Arc<RenderImage>>,
    want: VecDeque<i64>,
    in_flight: HashSet<i64>,
    failed: HashSet<i64>,
    to_drop: Vec<Arc<RenderImage>>,
}

impl EventEmitter<CharactersViewEvent> for CharactersView {}

impl CharactersView {
    pub fn new(shared: Arc<Shared>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            motion: Default::default(),
            shared,
            scroll: ScrollHandle::new(),
            alt: Default::default(),
            scope: 0,
            groups: Vec::new(),
            top: Vec::new(),
            clusters: Vec::new(),
            sort: GroupSort::MostImages,
            ident_collapsed: false,
            unnamed_collapsed: false,
            selected: Vec::new(),
            anchor: None,
            loaded_once: false,
            load_gen: 0,
            tile_px: 160.0,
            crops: HashMap::new(),
            want: VecDeque::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            to_drop: Vec::new(),
        }
    }

    /// Show the top-level Characters page.
    pub fn show_top(&mut self, cx: &mut Context<Self>) {
        self.scope = 0;
        self.selected.clear();
        self.anchor = None;
        self.reload(cx);
    }

    /// Show one group's page.
    pub fn show_group(&mut self, group_id: i64, cx: &mut Context<Self>) {
        self.scope = group_id;
        self.selected.clear();
        self.anchor = None;
        self.reload(cx);
    }

    /// Rebuild every tile and sort the unnamed groups. Keeps the scope.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load(true, cx);
    }

    /// Update the tiles in place. Existing tiles keep their position. A new
    /// group appends at the end. Safe to call during a scan.
    #[allow(dead_code)]
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.load(false, cx);
    }

    fn load(&mut self, full: bool, cx: &mut Context<Self>) {
        self.load_gen += 1;
        let gen = self.load_gen;
        let full = full || !self.loaded_once || (self.top.is_empty() && self.clusters.is_empty());
        let scope = self.scope;
        let lib = self.shared.lib.clone();
        let px = self.shared.prefs().active_size().clamp(72, 320) as f32;
        let task = cx.background_executor().spawn(async move { compute(&lib, scope, full) });
        cx.spawn(async move |this, cx| {
            let data = task.await;
            let _ = this.update(cx, |this, cx| {
                if gen != this.load_gen {
                    return;
                }
                this.tile_px = px;
                this.apply(data, cx);
            });
        })
        .detach();
    }

    fn apply(&mut self, data: Loaded, cx: &mut Context<Self>) {
        self.loaded_once = true;
        self.groups = data.groups;
        self.sort = data.sort;
        self.ident_collapsed = data.ident_collapsed;
        self.unnamed_collapsed = data.unnamed_collapsed;
        if data.full {
            self.top = data.top;
            self.clusters = data.clusters;
        } else {
            merge(&mut self.top, data.top);
            merge(&mut self.clusters, data.clusters);
        }
        let _ = data.scope;
        let all: Vec<TileKey> = self.top.iter().chain(&self.clusters).map(|t| t.key).collect();
        self.selected.retain(|k| all.contains(k));
        if let Some(a) = self.anchor {
            if !all.contains(&a) {
                self.anchor = None;
            }
        }
        self.plan_crops();
        cx.notify();
    }

    /// Free crops that no tile shows. Queue the missing ones, top tiles first.
    fn plan_crops(&mut self) {
        let mut needed: Vec<i64> = Vec::new();
        for t in self.top.iter().chain(&self.clusters) {
            for f in &t.faces {
                if *f != 0 && !needed.contains(f) {
                    needed.push(*f);
                }
            }
        }
        let keep: HashSet<i64> = needed.iter().copied().collect();
        let stale: Vec<i64> = self.crops.keys().filter(|k| !keep.contains(k)).copied().collect();
        for k in stale {
            if let Some(img) = self.crops.remove(&k) {
                self.to_drop.push(img);
            }
        }
        self.failed.retain(|k| keep.contains(k));
        self.want = needed
            .into_iter()
            .filter(|f| !self.crops.contains_key(f) && !self.in_flight.contains(f) && !self.failed.contains(f))
            .collect();
    }

    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.in_flight.len() < MAX_CROPS_IN_FLIGHT {
            let Some(face) = self.want.pop_front() else { break };
            self.in_flight.insert(face);
            let lib = self.shared.lib.clone();
            let task = cx.background_executor().spawn(async move { load_crop(&lib, face) });
            cx.spawn(async move |this, cx| {
                let img = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.in_flight.remove(&face);
                    match img {
                        Some(img) => {
                            let still_needed = this.top.iter().chain(&this.clusters).any(|t| t.faces.contains(&face));
                            if still_needed {
                                this.crops.insert(face, img);
                            } else {
                                this.to_drop.push(img);
                            }
                        }
                        None => {
                            this.failed.insert(face);
                        }
                    }
                    this.pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn set_collapsed(&mut self, identified: bool, collapsed: bool, cx: &mut Context<Self>) {
        let key = if identified { KEY_CHARS_IDENTIFIED_COLLAPSED } else { KEY_CHARS_UNNAMED_COLLAPSED };
        if identified {
            self.ident_collapsed = collapsed;
        } else {
            self.unnamed_collapsed = collapsed;
        }
        let lib = self.shared.lib.clone();
        cx.background_executor().spawn(async move { save_collapsed(&lib, key, collapsed) }).detach();
        cx.notify();
    }

    fn set_sort(&mut self, sort: GroupSort, cx: &mut Context<Self>) {
        self.sort = sort;
        let lib = self.shared.lib.clone();
        cx.background_executor().spawn(async move { save_sort(&lib, CHARS_SORT_KEY, sort) }).detach();
        self.reload(cx);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.scope == 0 {
            return;
        }
        let parent = self.groups.iter().find(|g| g.id == self.scope).map(|g| g.parent_id).unwrap_or(0);
        self.show_group(parent, cx);
    }

    fn tile_visible(&self, key: TileKey) -> bool {
        match key {
            TileKey::Cluster(_) => !self.unnamed_collapsed,
            _ => self.scope != 0 || !self.ident_collapsed,
        }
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
        let order: Vec<TileKey> = self.top.iter().chain(&self.clusters).map(|t| t.key).collect();
        let a = self.anchor.and_then(|a| order.iter().position(|k| *k == a));
        let b = order.iter().position(|k| *k == key);
        let (Some(a), Some(b)) = (a, b) else {
            self.toggle_selection(key, cx);
            return;
        };
        for k in &order[a.min(b)..=a.max(b)] {
            if self.tile_visible(*k) && !matches!(k, TileKey::Group(_)) && !self.selected.contains(k) {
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

    fn tile_click(&mut self, tile: &Tile, ev: &ClickEvent, cx: &mut Context<Self>) {
        if ev.is_right_click() {
            return;
        }
        match tile.key {
            TileKey::Group(id) => self.show_group(id, cx),
            key => {
                if ev.click_count() >= 2 {
                    self.clear_selection(cx);
                    match key {
                        TileKey::Named(id) => cx.emit(CharactersViewEvent::OpenCharacter(id, tile.name.clone())),
                        TileKey::Cluster(id) => {
                            cx.emit(CharactersViewEvent::OpenStyleCluster(id, "Unnamed character".to_string()))
                        }
                        TileKey::Group(_) => {}
                    }
                } else if ev.modifiers().shift {
                    self.select_range_to(key, cx);
                } else {
                    self.toggle_selection(key, cx);
                }
            }
        }
    }

    /// Run a DB job off the UI thread, then reload or refresh and tell the
    /// lead to reload the sidebar.
    fn run_job(
        &mut self,
        full: bool,
        clear_selection: bool,
        job: impl FnOnce(&Library) -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let lib = self.shared.lib.clone();
        let task = cx.background_executor().spawn(async move { job(&lib) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |this, cx| match r {
                Ok(()) => {
                    if clear_selection {
                        this.selected.clear();
                        this.anchor = None;
                    }
                    this.load(full, cx);
                    cx.emit(CharactersViewEvent::LibraryChanged);
                }
                Err(e) => cx.emit(CharactersViewEvent::Status(e)),
            });
        })
        .detach();
    }

    fn ignore_keys(&mut self, keys: Vec<TileKey>, cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        self.run_job(
            false,
            true,
            move |lib| {
                for key in keys {
                    let r = match key {
                        TileKey::Named(c) => lib.ignore_style_faces(Some(c), None, None),
                        TileKey::Cluster(c) => lib.ignore_style_faces(None, Some(c), None),
                        TileKey::Group(_) => Ok(()),
                    };
                    r.map_err(|e| e.to_string())?;
                }
                Ok(())
            },
            cx,
        );
    }

    fn ignore_selected(&mut self, cx: &mut Context<Self>) {
        let keys = self.selected.clone();
        self.ignore_keys(keys, cx);
    }

    fn tile_menu(
        me: WeakEntity<Self>,
        key: TileKey,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(v) = me.upgrade() else { return menu };
        let (shared, selected) = {
            let v = v.read(cx);
            (v.shared.clone(), v.selected.clone())
        };
        let mut menu = menu;
        match key {
            TileKey::Named(id) => {
                let m = me.clone();
                menu = menu.item(PopupMenuItem::new("Rename…").on_click(move |_, window, cx| {
                    let m = m.clone();
                    input_dialog(
                        window,
                        cx,
                        "Rename Character",
                        "Rename",
                        String::new(),
                        Rc::new(move |name, cx| {
                            let _ = m.update(cx, |this, cx| {
                                this.run_job(
                                    true,
                                    false,
                                    move |lib| lib.rename_character(id, &name).map_err(|e| e.to_string()),
                                    cx,
                                )
                            });
                        }),
                    );
                }));
                let m = me.clone();
                menu = menu.item(PopupMenuItem::new("Clear name (make unnamed)").on_click(move |_, _, cx| {
                    let _ = m.update(cx, |this, cx| {
                        this.run_job(true, false, move |lib| lib.unname_character(id).map_err(|e| e.to_string()), cx)
                    });
                }));
                let m = me.clone();
                menu = menu.item(PopupMenuItem::new("Delete character").on_click(move |_, _, cx| {
                    let _ = m.update(cx, |this, cx| {
                        this.run_job(true, false, move |lib| lib.delete_character(id).map_err(|e| e.to_string()), cx)
                    });
                }));
            }
            TileKey::Cluster(id) => {
                let m = me.clone();
                let shared = shared.clone();
                let selected = selected.clone();
                menu = menu.item(PopupMenuItem::new("Name this group…").on_click(move |_, window, cx| {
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
                    crate::characters::name_style_clusters_dialog(
                        shared.clone(),
                        ids,
                        move |_, cx| {
                            let _ = m.update(cx, |this, cx| {
                                this.selected.clear();
                                this.anchor = None;
                                this.reload(cx);
                                cx.emit(CharactersViewEvent::LibraryChanged);
                            });
                        },
                        window,
                        cx,
                    );
                }));
            }
            TileKey::Group(_) => return menu,
        }
        let label = if selected.len() > 1 { "Ignore selected" } else { "Ignore this group" };
        let m = me.clone();
        menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
            let _ = m.update(cx, |this, cx| {
                let keys = if this.selected.contains(&key) { this.selected.clone() } else { vec![key] };
                this.ignore_keys(keys, cx);
            });
        }))
    }

    fn crop_el(&self, face: i64, size: f32) -> AnyElement {
        match self.crops.get(&face) {
            Some(img_data) => img(img_data.clone())
                .size(px(size))
                .aspect_ratio(1.0)
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => div().size(px(size)).flex_none().bg(rgb(0x2c2c33)).into_any_element(),
        }
    }

    fn tile_el(&self, tile: &Tile, cx: &mut Context<Self>) -> AnyElement {
        let size = self.tile_px;
        let id: ElementId = match tile.key {
            TileKey::Named(i) => ("ctile-n", i as usize).into(),
            TileKey::Cluster(i) => ("ctile-c", i as usize).into(),
            TileKey::Group(i) => ("ctile-g", i as usize).into(),
        };
        let selected = self.selected.contains(&tile.key);
        let picture = match tile.key {
            TileKey::Group(_) if tile.faces.is_empty() => div()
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
                let mut grid = div()
                    .size(px(size))
                    .flex_none()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .bg(rgb(0x2c2c33));
                for r in 0..3 {
                    let mut row = div().flex().flex_row().flex_none();
                    for c in 0..3 {
                        let cell_el = div().size(px(cell)).flex_none().overflow_hidden();
                        row = row.child(match tile.faces.get(r * 3 + c) {
                            Some(f) => cell_el.child(self.crop_el(*f, cell)),
                            None => cell_el,
                        });
                    }
                    grid = grid.child(row);
                }
                grid.into_any_element()
            }
            _ => match alt_src(tile.key).and_then(|src| self.alt.image_for(&src)) {
                Some(image) => alt_image(image, size),
                None => self.crop_el(tile.faces.first().copied().unwrap_or(0), size),
            },
        };
        let named = !matches!(tile.key, TileKey::Cluster(_));
        let label = div()
            .w(px(size))
            .text_sm()
            .text_center()
            .text_color(if named { rgb(0xdddddd) } else { rgb(0x888888) })
            .child(format!("{} ({})", tile.name, tile.count));
        let t = tile.clone();
        let el = div()
            .id(id)
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_md()
            .cursor_pointer()
            .bg(if selected { rgb(0x2f4f7f) } else { rgb(0x1c1c1f) })
            .hover(|s| s.bg(if selected { rgb(0x2f4f7f) } else { rgb(0x2c2c33) }))
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| this.tile_click(&t, ev, cx)))
            .child(picture)
            .child(label);
        let Some(src) = alt_src(tile.key) else {
            return el.into_any_element();
        };
        let el = el.on_hover(cx.listener(move |this, on: &bool, window, cx| {
            crate::altpreview::hover(this, src.clone(), *on, window, cx)
        }));
        let me = cx.entity().downgrade();
        let key = tile.key;
        el.context_menu(move |menu, window, cx| CharactersView::tile_menu(me.clone(), key, menu, window, cx))
            .into_any_element()
    }
}

/// Merge `wanted` into `tiles` in place. Gone tiles go, kept tiles update,
/// new tiles append at the end.
fn merge(tiles: &mut Vec<Tile>, wanted: Vec<Tile>) {
    tiles.retain(|t| wanted.iter().any(|w| w.key == t.key));
    for w in wanted {
        match tiles.iter_mut().find(|t| t.key == w.key) {
            Some(t) => *t = w,
            None => tiles.push(w),
        }
    }
}

/// Load every tile of one scope.
fn compute(lib: &Library, scope: i64, full: bool) -> Loaded {
    let all_groups = lib.character_groups().unwrap_or_default();
    let subgroups: Vec<&CharacterGroup> = all_groups.iter().filter(|g| g.parent_id == scope).collect();
    let members = lib.character_group_members().unwrap_or_default();
    let all_characters = lib.characters().unwrap_or_default();
    let sort = load_sort(lib, CHARS_SORT_KEY);
    let ident_collapsed = load_collapsed(lib, KEY_CHARS_IDENTIFIED_COLLAPSED);
    let unnamed_collapsed = load_collapsed(lib, KEY_CHARS_UNNAMED_COLLAPSED);

    let (characters, clusters) = if scope == 0 {
        let grouped: HashSet<i64> = members.values().flatten().copied().collect();
        let characters: Vec<_> = all_characters.into_iter().filter(|(c, _)| !grouped.contains(&c.id)).collect();
        let raw = lib.unnamed_style_clusters().unwrap_or_default();
        let clusters = if full {
            let info = match sort {
                GroupSort::MostImages | GroupSort::FewestImages => Vec::new(),
                GroupSort::Newest | GroupSort::Oldest => lib.unnamed_group_info(true, false).unwrap_or_default(),
                GroupSort::Similar => lib.unnamed_group_info(true, true).unwrap_or_default(),
            };
            sort_groups(raw, &info, sort)
        } else {
            raw
        };
        (characters, clusters)
    } else {
        let ids = members.get(&scope).cloned().unwrap_or_default();
        let characters: Vec<_> = all_characters.into_iter().filter(|(c, _)| ids.contains(&c.id)).collect();
        (characters, Vec::new())
    };

    let reps = lib.representative_faces(true).unwrap_or_default();
    let cluster_reps = lib.cluster_representative_faces(true).unwrap_or_default();
    let mut top = Vec::new();
    for g in subgroups {
        let count = members.get(&g.id).map(|m| m.len() as i64).unwrap_or(0);
        let owners = lib.characters_under_group(g.id).unwrap_or_default();
        let pool = lib.style_faces_of_characters(&owners).unwrap_or_default();
        let owner_reps: HashMap<i64, i64> =
            owners.iter().map(|c| (*c, reps.get(c).copied().unwrap_or(0))).collect();
        let faces = pick_faces(g.id, &owners, &owner_reps, &pool);
        top.push(Tile { key: TileKey::Group(g.id), name: g.name.clone(), count, faces });
    }
    for (c, count) in &characters {
        let face = reps.get(&c.id).copied().unwrap_or(0);
        top.push(Tile { key: TileKey::Named(c.id), name: c.name.clone(), count: *count, faces: vec![face] });
    }
    let clusters = clusters
        .into_iter()
        .map(|(id, count)| Tile {
            key: TileKey::Cluster(id),
            name: if id == NOISE_CLUSTER_ID { "Unclear" } else { "Unnamed" }.to_string(),
            count,
            faces: vec![cluster_reps.get(&id).copied().unwrap_or(0)],
        })
        .collect();
    Loaded { scope, groups: all_groups, top, clusters, sort, ident_collapsed, unnamed_collapsed, full }
}

/// The cached crop of a stylised face, or a fresh render that is cached.
fn load_crop(lib: &Library, face_id: i64) -> Option<Arc<RenderImage>> {
    let ft = pichouse::db::open_style_face_thumbs().ok();
    let cached = ft.as_ref().and_then(|ft| ft.get(face_id).ok().flatten());
    let jpeg = match cached {
        Some(j) => j,
        None => {
            let face = lib.style_face_by_id(face_id).ok().flatten()?;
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

/// A small deterministic random generator (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Pick up to 9 face ids for a folder mosaic. Same rule as the GTK mosaic:
/// one representative face per member, then random faces of random members.
fn pick_faces(folder_id: i64, owners: &[i64], reps: &HashMap<i64, i64>, pool: &[(i64, i64)]) -> Vec<i64> {
    let mut out: Vec<i64> = Vec::new();
    for o in owners {
        if out.len() >= MOSAIC_CELLS {
            break;
        }
        let rep = reps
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
    let mut left: Vec<(i64, Vec<i64>)> = Vec::new();
    for o in owners {
        let faces: Vec<i64> =
            pool.iter().filter(|(p, f)| p == o && !out.contains(f)).map(|(_, f)| *f).collect();
        if !faces.is_empty() {
            left.push((*o, faces));
        }
    }
    let seed = (folder_id as u64).wrapping_mul(0x1000_0000_01B3) ^ (pool.len() as u64);
    let mut rng = Rng(seed);
    while out.len() < MOSAIC_CELLS && !left.is_empty() {
        let mi = rng.below(left.len());
        let faces = &mut left[mi].1;
        let fi = rng.below(faces.len());
        out.push(faces.swap_remove(fi));
        if faces.is_empty() {
            left.swap_remove(mi);
        }
    }
    out
}

impl Render for CharactersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for img in self.to_drop.drain(..) {
            cx.drop_image(img, Some(window));
        }
        if !self.want.is_empty() {
            self.pump(cx);
        }
        let me = cx.entity().downgrade();

        let title = self
            .groups
            .iter()
            .find(|g| g.id == self.scope)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| "Characters".to_string());
        let mut bar = div().flex().flex_row().items_center().gap_2().px_2().pt_2().pb_1().h(px(44.0));
        if self.scope != 0 {
            bar = bar.child(
                Button::new("chars-back")
                    .small()
                    .label("←")
                    .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
            );
        }
        bar = bar.child(
            div().flex_1().text_lg().font_weight(FontWeight::BOLD).text_color(rgb(0xdddddd)).child(title),
        );
        let n_sel = self.selected.len();
        if n_sel > 0 {
            let word = if n_sel == 1 { "group" } else { "groups" };
            bar = bar
                .child(div().text_color(rgb(0x888888)).child(format!("{n_sel} {word} selected")))
                .child(
                    Button::new("chars-ignore-sel")
                        .small()
                        .label("Ignore selected")
                        .on_click(cx.listener(|this, _, _, cx| this.ignore_selected(cx))),
                )
                .child(
                    Button::new("chars-clear-sel")
                        .small()
                        .label("Clear selection")
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx))),
                );
        }

        let mut content = div().flex().flex_col().w_full();
        if self.loaded_once && self.top.is_empty() && self.clusters.is_empty() {
            content = content.child(
                div()
                    .mt_4()
                    .mx_3()
                    .text_color(rgb(0x888888))
                    .child("No stylised faces yet. Turn on stylised face detection in Settings → Characters, then scan."),
            );
        }

        let show_ident_header = self.scope == 0;
        let n_top = self.top.len();
        let m = me.clone();
        if let Some(h) = section_header(
            "chars-identified",
            "Identified",
            n_top,
            show_ident_header,
            self.ident_collapsed,
            None,
            move |c, _, cx| {
                let _ = m.update(cx, |this, cx| this.set_collapsed(true, c, cx));
            },
        ) {
            content = content.child(h);
        }
        if section_visible(n_top, show_ident_header, self.ident_collapsed) {
            let tiles: Vec<AnyElement> = self.top.clone().iter().map(|t| self.tile_el(t, cx)).collect();
            content = content.child(tile_flow().children(tiles));
        }

        let n_cl = self.clusters.len();
        let m = me.clone();
        let m2 = me.clone();
        let sort = sort_menu(self.sort, move |s, _, cx| {
            let _ = m2.update(cx, |this, cx| this.set_sort(s, cx));
        });
        if let Some(h) = section_header(
            "chars-unidentified",
            "Unidentified",
            n_cl,
            true,
            self.unnamed_collapsed,
            Some(sort),
            move |c, _, cx| {
                let _ = m.update(cx, |this, cx| this.set_collapsed(false, c, cx));
            },
        ) {
            content = content.child(h);
        }
        if section_visible(n_cl, true, self.unnamed_collapsed) {
            let tiles: Vec<AnyElement> = self.clusters.clone().iter().map(|t| self.tile_el(t, cx)).collect();
            content = content.child(tile_flow().children(tiles));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1c1c1f))
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(div().id("chars-scroll").size_full().overflow_y_scroll().track_scroll(&self.scroll).child(content))
                    .child(crate::smoothscroll::layer(&self.motion, &self.scroll))
                .child(gpui_kit::component::scroll::Scrollbar::vertical(&self.scroll)),
            )
    }
}

impl crate::altpreview::HasAlt for CharactersView {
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
        TileKey::Named(id) => Some(crate::grid::Source::Character(id)),
        TileKey::Cluster(id) => Some(crate::grid::Source::StyleCluster(id)),
        TileKey::Group(_) => None,
    }
}
