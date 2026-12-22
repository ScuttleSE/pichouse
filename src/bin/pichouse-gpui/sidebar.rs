//! The sidebar tree: albums with their folders, virtual albums, and the leaf
//! sections. It reads the DB in `reload` and emits `SidebarEvent::Select`.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::{Album, Folder, VirtualAlbum};

use crate::grid::Source;
use crate::Shared;

const ROW_H: f32 = 24.0;

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Header(&'static str),
    Album(i64),
    Folder(i64),
    VAlbum(i64),
    NewFiles,
    Missing,
}

struct Row {
    key: Key,
    depth: usize,
    label: String,
    count: Option<i64>,
    has_children: bool,
    source: Option<Source>,
}

#[derive(Default)]
struct TreeData {
    albums: Vec<Album>,
    album_kids: HashMap<i64, Vec<i64>>,
    album_folders: HashMap<i64, Vec<Folder>>,
    unassigned: Vec<Folder>,
    folder_counts: HashMap<i64, i64>,
    valbums: Vec<VirtualAlbum>,
    valbum_kids: HashMap<i64, Vec<i64>>,
    new_count: i64,
    missing_count: i64,
}

pub enum SidebarEvent {
    Select(Source, String),
}

pub struct Sidebar {
    shared: Arc<Shared>,
    data: TreeData,
    expanded: HashSet<Key>,
    rows: Vec<Row>,
    selected: Option<Key>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let mut expanded = HashSet::new();
        expanded.insert(Key::Header("Albums"));
        expanded.insert(Key::Header("Virtual Albums"));
        let mut s = Sidebar {
            shared,
            data: TreeData::default(),
            expanded,
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
        };
        s.reload(cx);
        s
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let lib = &self.shared.lib;
        let mut d = TreeData::default();
        d.albums = lib.albums().unwrap_or_default();
        d.albums.sort_by_key(|a| a.name.to_lowercase());
        for a in &d.albums {
            d.album_kids.entry(a.parent_id).or_default().push(a.id);
        }
        let folder_album = lib.folder_albums().unwrap_or_default();
        for f in lib.folders().unwrap_or_default() {
            match folder_album.get(&f.id) {
                Some(aid) => d.album_folders.entry(*aid).or_default().push(f),
                None => d.unassigned.push(f),
            }
        }
        for v in d.album_folders.values_mut() {
            v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        }
        d.unassigned.sort_by(|a, b| a.path.cmp(&b.path));
        d.folder_counts = lib.folder_photo_counts().unwrap_or_default();
        d.valbums = lib.virtual_albums().unwrap_or_else(|e| {
            log::warn!("sidebar: virtual_albums failed: {e}");
            Vec::new()
        });
        log::debug!("sidebar: reload, {} virtual albums", d.valbums.len());
        d.valbums.sort_by_key(|v| v.name.to_lowercase());
        for v in &d.valbums {
            d.valbum_kids.entry(v.parent_id).or_default().push(v.id);
        }
        d.new_count = lib
            .new_photos_count(self.shared.prefs.new_max_age_secs())
            .unwrap_or(0);
        d.missing_count = lib.missing_photo_count().unwrap_or(0);
        self.data = d;
        self.rebuild();
        cx.notify();
    }

    fn album_count(&self, id: i64) -> i64 {
        let d = &self.data;
        let own: i64 = d
            .album_folders
            .get(&id)
            .map(|fs| fs.iter().map(|f| d.folder_counts.get(&f.id).copied().unwrap_or(0)).sum())
            .unwrap_or(0);
        let kids: i64 = d
            .album_kids
            .get(&id)
            .map(|k| k.iter().map(|c| self.album_count(*c)).sum())
            .unwrap_or(0);
        own + kids
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        let d = &self.data;
        if d.new_count > 0 {
            rows.push(Row {
                key: Key::NewFiles,
                depth: 0,
                label: "New Files".into(),
                count: Some(d.new_count),
                has_children: false,
                source: Some(Source::NewFiles),
            });
        }
        if d.missing_count > 0 {
            rows.push(Row {
                key: Key::Missing,
                depth: 0,
                label: "Missing Files".into(),
                count: Some(d.missing_count),
                has_children: false,
                source: Some(Source::Missing),
            });
        }

        let header = Key::Header("Albums");
        rows.push(Row {
            key: header.clone(),
            depth: 0,
            label: "Albums".into(),
            count: None,
            has_children: true,
            source: None,
        });
        if self.expanded.contains(&header) {
            self.push_albums(0, 1, &mut rows);
        }

        if !d.unassigned.is_empty() {
            let header = Key::Header("New folders");
            rows.push(Row {
                key: header.clone(),
                depth: 0,
                label: "New folders".into(),
                count: Some(d.unassigned.len() as i64),
                has_children: true,
                source: None,
            });
            if self.expanded.contains(&header) {
                for f in &d.unassigned {
                    rows.push(self.folder_row(f, 1));
                }
            }
        }

        if !d.valbums.is_empty() {
            let header = Key::Header("Virtual Albums");
            rows.push(Row {
                key: header.clone(),
                depth: 0,
                label: "Virtual Albums".into(),
                count: None,
                has_children: true,
                source: None,
            });
            if self.expanded.contains(&header) {
                self.push_valbums(0, 1, &mut rows);
            }
        }
        self.rows = rows;
    }

    fn folder_row(&self, f: &Folder, depth: usize) -> Row {
        Row {
            key: Key::Folder(f.id),
            depth,
            label: f.name.clone(),
            count: self.data.folder_counts.get(&f.id).copied(),
            has_children: false,
            source: Some(Source::Folder(f.id)),
        }
    }

    fn push_albums(&self, parent: i64, depth: usize, rows: &mut Vec<Row>) {
        let d = &self.data;
        let Some(kids) = d.album_kids.get(&parent) else { return };
        for id in kids {
            let Some(a) = d.albums.iter().find(|a| a.id == *id) else { continue };
            let has_children = !a.squashed
                && (d.album_kids.get(id).is_some_and(|k| !k.is_empty())
                    || d.album_folders.get(id).is_some_and(|f| !f.is_empty()));
            let key = Key::Album(*id);
            rows.push(Row {
                key: key.clone(),
                depth,
                label: a.name.clone(),
                count: Some(self.album_count(*id)),
                has_children,
                source: a.squashed.then_some(Source::SquashedAlbum(*id)),
            });
            if has_children && self.expanded.contains(&key) {
                self.push_albums(*id, depth + 1, rows);
                if let Some(fs) = d.album_folders.get(id) {
                    for f in fs {
                        rows.push(self.folder_row(f, depth + 1));
                    }
                }
            }
        }
    }

    fn push_valbums(&self, parent: i64, depth: usize, rows: &mut Vec<Row>) {
        let d = &self.data;
        let Some(kids) = d.valbum_kids.get(&parent) else { return };
        for id in kids {
            let Some(v) = d.valbums.iter().find(|v| v.id == *id) else { continue };
            let has_children = d.valbum_kids.get(id).is_some_and(|k| !k.is_empty());
            let key = Key::VAlbum(*id);
            rows.push(Row {
                key: key.clone(),
                depth,
                label: v.name.clone(),
                count: None,
                has_children,
                source: Some(Source::VirtualAlbum(*id)),
            });
            if has_children && self.expanded.contains(&key) {
                self.push_valbums(*id, depth + 1, rows);
            }
        }
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        let key = row.key.clone();
        if !self.expanded.insert(key.clone()) {
            self.expanded.remove(&key);
        }
        self.rebuild();
        cx.notify();
    }

    fn click(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        match row.source.clone() {
            Some(src) => {
                self.selected = Some(row.key.clone());
                cx.emit(SidebarEvent::Select(src, row.label.clone()));
                cx.notify();
            }
            None => self.toggle(ix, cx),
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        range
            .map(|ix| {
                let row = &self.rows[ix];
                let sel = self.selected.as_ref() == Some(&row.key);
                let is_header = matches!(row.key, Key::Header(_));
                let arrow = if !row.has_children {
                    ""
                } else if self.expanded.contains(&row.key) {
                    "▾"
                } else {
                    "▸"
                };
                div()
                    .id(("side", ix))
                    .h(px(ROW_H))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .pl(px(4.0 + row.depth as f32 * 14.0))
                    .pr_2()
                    .text_sm()
                    .when(is_header, |d| d.font_weight(FontWeight::SEMIBOLD).mt_1())
                    .when(sel, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!sel, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.click(ix, cx)))
                    .child(
                        div()
                            .id(("arrow", ix))
                            .w(px(14.0))
                            .flex_none()
                            .text_color(rgb(0x999999))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle(ix, cx);
                            }))
                            .child(arrow),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(row.label.clone()),
                    )
                    .children(row.count.map(|n| {
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(0x888888))
                            .child(n.to_string())
                    }))
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for Sidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().py_1().child(
            uniform_list("sidebar", self.rows.len(), cx.processor(Self::render_rows))
                .track_scroll(&self.scroll)
                .size_full(),
        )
    }
}
