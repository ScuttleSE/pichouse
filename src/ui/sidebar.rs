//! The sidebar tree: albums with their folders, virtual albums, and the leaf
//! sections. It reads the DB in `reload` and emits `SidebarEvent`s. Rows have
//! context menus and drag and drop.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::Button;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::{FingerprintScope, LookupMode};
use pichouse::stashbox::Provider;
use pichouse::model::{Album, AlbumKind, Folder, VirtualAlbum};

use crate::dnd::DraggedPhotos;
use crate::grid::Source;
use crate::sidebar_albumtree::{file_subtree_under_album, DragKey, DraggedNode};
use crate::sidebar_dialogs::{confirm_dialog, input_dialog};
use crate::sidebar_nftree::{self as nftree, NfNode};
use crate::Shared;
mod folder_albums;
mod selection;
use selection::{mi, Selection};

const ROW_H: f32 = 24.0;
/// The settings key GTK uses for the expanded node ids.
const EXPANDED_KEY: &str = "sidebar_expanded";

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Header(&'static str),
    Album(i64),
    Folder(i64),
    VAlbum(i64),
    NfDir(String),
    NfParent(String),
    NewFiles,
    Missing,
    Problems(Option<pichouse::db::problems::Problem>),
    Person(i64),
    PersonGroup(i64),
    Character(i64),
    CharGroup(i64),
    IgnoredFaces,
    IgnoredChars,
    ImmichServer(i64),
    ImmichTimeline(i64),
    ImmichAlbum(i64, String),
}

impl Key {
    fn fingerprint_scope(&self) -> Option<FingerprintScope> {
        match self {
            Key::Folder(id) => Some(FingerprintScope::Folder(*id)),
            Key::Album(id) => Some(FingerprintScope::Album(*id)),
            Key::VAlbum(id) => Some(FingerprintScope::VirtualAlbum(*id)),
            Key::NfDir(path) => Some(FingerprintScope::UnassignedDirectory(path.clone())),
            _ => None,
        }
    }

    /// The node id. It matches the GTK sidebar ids.
    fn id(&self) -> String {
        match self {
            Key::Header("Albums") => "albumsheader".into(),
            Key::Header("Immich") => "immichheader".into(),
            Key::ImmichServer(i) => format!("immichserver:{i}"),
            Key::ImmichTimeline(i) => format!("immichtimeline:{i}"),
            Key::ImmichAlbum(i, u) => format!("immichalbum:{i}:{u}"),
            Key::Header("New folders") => "newfolders".into(),
            Key::Header("People") => "peopleheader".into(),
            Key::Header("Characters") => "charactersheader".into(),
            Key::Header("Ignored") => "ignoredheader".into(),
            Key::Person(i) => format!("person:{i}"),
            Key::PersonGroup(i) => format!("persongroup:{i}"),
            Key::Character(i) => format!("character:{i}"),
            Key::CharGroup(i) => format!("charactergroup:{i}"),
            Key::IgnoredFaces => "ignoredfaces".into(),
            Key::IgnoredChars => "ignoredchars".into(),
            Key::Header(_) => "virtualheader".into(),
            Key::Album(i) => format!("album:{i}"),
            Key::Folder(i) => format!("folder:{i}"),
            Key::VAlbum(i) => format!("valbum:{i}"),
            Key::NfDir(p) => format!("{}{p}", nftree::NFDIR_PREFIX),
            Key::NfParent(p) => format!("{}{p}", nftree::NFPARENT_PREFIX),
            Key::NewFiles => "newfiles".into(),
            Key::Missing => "missingfiles".into(),
            Key::Problems(kind) => format!("problems:{}", kind.map_or(0, |p| p as i64)),
        }
    }

    fn parse(id: &str) -> Option<Key> {
        if id == "newfolders" {
            return Some(Key::Header("New folders"));
        }
        match id {
            "problems:0" => return Some(Key::Problems(None)),
            "peopleheader" => return Some(Key::Header("People")),
            "charactersheader" => return Some(Key::Header("Characters")),
            "ignoredheader" => return Some(Key::Header("Ignored")),
            "immichheader" => return Some(Key::Header("Immich")),
            _ => {}
        }
        if id == "virtualheader" {
            return Some(Key::Header("Virtual Albums"));
        }
        if let Some(p) = id.strip_prefix(nftree::NFDIR_PREFIX) {
            return Some(Key::NfDir(p.to_string()));
        }
        if let Some(p) = id.strip_prefix(nftree::NFPARENT_PREFIX) {
            return Some(Key::NfParent(p.to_string()));
        }
        let num = |p: &str| id.strip_prefix(p).and_then(|s| s.parse::<i64>().ok());
        if let Some(i) = num("immichserver:") {
            return Some(Key::ImmichServer(i));
        }
        if let Some(i) = num("album:") {
            return Some(Key::Album(i));
        }
        if let Some(i) = num("persongroup:") {
            return Some(Key::PersonGroup(i));
        }
        if let Some(i) = num("person:") {
            return Some(Key::Person(i));
        }
        if let Some(i) = num("charactergroup:") {
            return Some(Key::CharGroup(i));
        }
        if let Some(i) = num("character:") {
            return Some(Key::Character(i));
        }
        if let Some(i) = num("folder:") {
            return Some(Key::Folder(i));
        }
        num("valbum:").map(Key::VAlbum)
    }

    fn drag(&self) -> Option<DragKey> {
        match self {
            Key::Album(i) => Some(DragKey::Album(*i)),
            Key::Folder(i) => Some(DragKey::Folder(*i)),
            Key::VAlbum(i) => Some(DragKey::VAlbum(*i)),
            Key::NfDir(p) => Some(DragKey::NfDir(p.clone())),
            Key::NfParent(p) => Some(DragKey::NfParent(p.clone())),
            Key::Person(i) => Some(DragKey::Owner(false, *i)),
            Key::Character(i) => Some(DragKey::Owner(true, *i)),
            Key::PersonGroup(i) => Some(DragKey::FaceGroup(false, *i)),
            Key::CharGroup(i) => Some(DragKey::FaceGroup(true, *i)),
            _ => None,
        }
    }
}

struct Row {
    key: Key,
    depth: usize,
    label: String,
    count: Option<i64>,
    has_children: bool,
    source: Option<Source>,
    /// A synthetic "New folders" directory. A click shows its photos.
    dir: Option<String>,
    /// A click opens the People or Characters view.
    nav: Option<FacesNav>,
}

/// A person group or a character group.
struct GroupInfo {
    id: i64,
    parent_id: i64,
    name: String,
}

/// A target in the People or Characters view.
#[derive(Clone, Debug)]
pub enum FacesNav {
    People,
    PersonGroup(i64, String),
    Characters,
    CharGroup(i64, String),
}

#[derive(Default)]
struct TreeData {
    albums: Vec<Album>,
    album_kids: HashMap<i64, Vec<i64>>,
    album_folders: HashMap<i64, Vec<Folder>>,
    folders: HashMap<i64, Folder>,
    unassigned: HashSet<i64>,
    nf_tree: Vec<NfNode>,
    nf_labels: HashMap<String, String>,
    folder_counts: HashMap<i64, i64>,
    valbums: Vec<VirtualAlbum>,
    valbum_kids: HashMap<i64, Vec<i64>>,
    new_count: i64,
    missing_count: i64,
    persons: Vec<(pichouse::model::Person, i64)>,
    person_groups: Vec<GroupInfo>,
    person_group_kids: HashMap<i64, Vec<i64>>,
    person_group_members: HashMap<i64, Vec<i64>>,
    grouped_persons: HashSet<i64>,
    total_faces: i64,
    characters: Vec<(pichouse::model::Character, i64)>,
    char_groups: Vec<GroupInfo>,
    char_group_kids: HashMap<i64, Vec<i64>>,
    char_group_members: HashMap<i64, Vec<i64>>,
    grouped_chars: HashSet<i64>,
    total_style_faces: i64,
    show_ignored: bool,
    ignored_faces: i64,
    ignored_chars: i64,
    /// Folder id to (photo count, face-scanned count).
    face_scan: HashMap<i64, (i64, i64)>,
    /// The folders with an unassigned, not-ignored face.
    unassigned_faces: HashSet<i64>,
    immich_servers: Vec<(i64, String)>,
    /// The folders that sync with an Immich album.
    immich_linked: HashSet<i64>,
}

pub enum SidebarEvent {
    Status(String),
    GenerateFingerprints(Vec<FingerprintScope>),
    IdentifyVideos(Provider, Vec<FingerprintScope>, LookupMode),
    Select(Source, String),
    /// Show the photos under a directory. The root loads them with
    /// `Library::photos_under_dir(path, unassigned_only)`.
    ShowDir { path: String, unassigned_only: bool, title: String },
    /// The DB changed. The root reloads the grid.
    LibraryChanged,
    /// Open the People or Characters view.
    Faces(FacesNav),
    /// Make the missing thumbnails of a folder (unfinished only).
    EnrichFolder(i64),
    /// Make all thumbnails of a folder again.
    RescanFolder(i64),
    /// Persons, characters, or their groups changed. The root reloads the
    /// People and Characters views.
    FacesChanged,
    /// Scan the faces of an album (routed by its face type) or of folders
    /// (routed per folder). `rescan` clears the old scan state first.
    ScanFaces { album: Option<i64>, folders: Vec<i64>, rescan: bool },
    /// Quick assignment of the one-face photos in an album tree.
    QuickAssign { albums: Vec<i64>, style: bool },
    Immich(ImmichAction),
}

/// An Immich request from the sidebar. The root runs it.
#[derive(Clone)]
pub enum ImmichAction {
    Timeline(i64),
    /// Server id, album id, album name.
    Album(i64, String, String),
    RefreshAlbums,
    AlbumToLocal(i64, String, String),
    /// Folder id and name.
    SyncDialog(i64, String),
    SyncNow(i64),
    UploadFolder(i64, String),
    /// Album id and name.
    UploadAlbum(i64, String),
}

/// Where a drop lands.
#[derive(Clone, Copy)]
enum Target {
    Album(i64),
    AlbumsRoot,
    VAlbum(i64),
    VRoot,
    /// A person group (false) or a character group (true).
    FaceGroup(bool, i64),
    /// The People (false) or Characters (true) header.
    FaceRoot(bool),
}

pub struct Sidebar {
    problems: pichouse::db::problems::Counts,
    problem_generation: u64,
    /// The Immich albums per server. The root sets them.
    immich_albums: HashMap<i64, Vec<pichouse::model::ImmichAlbum>>,
    motion: crate::smoothscroll::MotionRef,
    shared: Arc<Shared>,
    data: TreeData,
    expanded: HashSet<Key>,
    rows: Vec<Row>,
    selection: Selection,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let mut s = Sidebar {
            problems: [0; 6],
            problem_generation: 0,
            immich_albums: HashMap::new(),
            motion: Default::default(),
            shared,
            data: TreeData::default(),
            expanded: HashSet::new(),
            rows: Vec::new(),
            selection: Selection::default(),
            scroll: UniformListScrollHandle::new(),
        };
        s.load_expansion();
        s.reload(cx);
        s
    }

    fn load_expansion(&mut self) {
        let raw = self.shared.lib.get_setting(EXPANDED_KEY, "").unwrap_or_default();
        self.expanded.clear();
        for id in raw.split('\n') {
            if let Some(k) = Key::parse(id) {
                self.expanded.insert(k);
            }
        }
        if raw.is_empty() {
            self.expanded.insert(Key::Header("Virtual Albums"));
        }
        self.expanded.insert(Key::Header("Albums"));
    }

    /// Save the expansion state. The Albums header is not saved.
    fn save_expansion(&self) {
        let ids: Vec<String> = self
            .expanded
            .iter()
            .filter(|k| **k != Key::Header("Albums"))
            .map(|k| k.id())
            .collect();
        let _ = self.shared.lib.set_setting(EXPANDED_KEY, &ids.join("\n"));
    }

    fn expand(&mut self, key: Key) {
        if self.expanded.insert(key) {
            self.save_expansion();
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let lib = &self.shared.lib;
        let mut d = TreeData::default();
        d.albums = lib.albums().unwrap_or_default();
        d.albums.sort_by_key(|a| a.name.to_lowercase());
        for a in &d.albums {
            d.album_kids.entry(a.parent_id).or_default().push(a.id);
        }
        let mut unassigned = Vec::new();
        let mut assigned_paths = Vec::new();
        for (f, album) in lib.sidebar_folders().unwrap_or_default() {
            match album {
                Some(aid) => {
                    assigned_paths.push(f.path.clone());
                    d.album_folders.entry(aid).or_default().push(f.clone());
                }
                None => {
                    unassigned.push((f.id, f.path.clone()));
                    d.unassigned.insert(f.id);
                }
            }
            d.folders.insert(f.id, f);
        }
        for v in d.album_folders.values_mut() {
            v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        }
        let roots: Vec<String> = lib.library_folders().unwrap_or_default().into_iter().map(|r| r.path).collect();
        d.nf_tree = nftree::build(&unassigned, &assigned_paths, &roots);
        d.nf_labels = nftree::header_labels(&d.nf_tree, &roots, &d.albums, &d.album_folders);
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
            .new_photos_count(self.shared.prefs().new_max_age_secs())
            .unwrap_or(0);
        d.missing_count = lib.missing_photo_count().unwrap_or(0);
        d.persons = lib.persons().unwrap_or_default();
        d.persons.sort_by_key(|(p, _)| p.name.to_lowercase());
        d.total_faces = lib.total_face_count().unwrap_or(0);
        d.person_groups = lib
            .person_groups()
            .unwrap_or_default()
            .into_iter()
            .map(|g| GroupInfo { id: g.id, parent_id: g.parent_id, name: g.name })
            .collect();
        d.person_groups.sort_by_key(|g| g.name.to_lowercase());
        for g in &d.person_groups {
            d.person_group_kids.entry(g.parent_id).or_default().push(g.id);
        }
        d.person_group_members = lib.person_group_members().unwrap_or_default();
        d.grouped_persons = d.person_group_members.values().flatten().copied().collect();
        d.characters = lib.characters().unwrap_or_default();
        d.characters.sort_by_key(|(c, _)| c.name.to_lowercase());
        d.total_style_faces = lib.total_style_face_count().unwrap_or(0);
        d.char_groups = lib
            .character_groups()
            .unwrap_or_default()
            .into_iter()
            .map(|g| GroupInfo { id: g.id, parent_id: g.parent_id, name: g.name })
            .collect();
        d.char_groups.sort_by_key(|g| g.name.to_lowercase());
        for g in &d.char_groups {
            d.char_group_kids.entry(g.parent_id).or_default().push(g.id);
        }
        d.char_group_members = lib.character_group_members().unwrap_or_default();
        d.grouped_chars = d.char_group_members.values().flatten().copied().collect();
        d.show_ignored = lib.get_setting(pichouse::prefs::KEY_SIDEBAR_SHOW_IGNORED, "0").map(|v| v == "1").unwrap_or(false);
        if d.show_ignored {
            d.ignored_faces = lib.ignored_face_photo_count().unwrap_or(0);
            d.ignored_chars = lib.ignored_style_face_photo_count().unwrap_or(0);
        }
        d.face_scan = lib.folder_face_scan_counts().unwrap_or_default();
        d.unassigned_faces = lib.folders_with_unassigned_faces().unwrap_or_default();
        d.immich_servers = lib.immich_servers().unwrap_or_default().into_iter().map(|s| (s.id, s.name)).collect();
        d.immich_linked = lib.linked_immich_folders().unwrap_or_default();
        self.data = d;
        self.refresh_problems(cx);
        self.rebuild();
        cx.notify();
    }

    pub fn refresh_problems(&mut self, cx: &mut Context<Self>) {
        self.problem_generation += 1;
        let generation = self.problem_generation;
        let lib = self.shared.lib.clone();
        let work = cx.background_executor().spawn(async move { lib.problem_counts() });
        cx.spawn(async move |this, cx| {
            if let Ok(counts) = work.await {
                let _ = this.update(cx, |s, cx| {
                    if generation == s.problem_generation && counts != s.problems {
                        s.problems = counts;
                        s.rebuild();
                        cx.notify();
                    }
                });
            }
        }).detach();
    }

    /// Reload after a DB change and tell the root.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        cx.emit(SidebarEvent::LibraryChanged);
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

    /// The (photo count, face-scanned count) of an album and its sub-albums.
    /// `depth` stops a cycle in a broken album tree.
    fn album_scan_totals(&self, id: i64, depth: u32) -> (i64, i64) {
        let d = &self.data;
        let mut t = (0, 0);
        if depth > 64 {
            return t;
        }
        for f in d.album_folders.get(&id).into_iter().flatten() {
            if let Some(&(a, b)) = d.face_scan.get(&f.id) {
                t.0 += a;
                t.1 += b;
            }
        }
        for &c in d.album_kids.get(&id).into_iter().flatten() {
            let (a, b) = self.album_scan_totals(c, depth + 1);
            t.0 += a;
            t.1 += b;
        }
        t
    }

    /// Report whether an album or a sub-album has an unassigned face.
    fn album_has_unassigned(&self, id: i64, depth: u32) -> bool {
        let d = &self.data;
        depth <= 64
            && (d.album_folders.get(&id).into_iter().flatten().any(|f| d.unassigned_faces.contains(&f.id))
                || d.album_kids.get(&id).into_iter().flatten().any(|&c| self.album_has_unassigned(c, depth + 1)))
    }

    /// The scan badge and the unassigned-face badge of a row.
    fn face_badges(&self, key: &Key) -> (bool, bool) {
        let ((total, done), unassigned) = match key {
            Key::Album(id) => (self.album_scan_totals(*id, 0), self.album_has_unassigned(*id, 0)),
            Key::Folder(id) => (
                self.data.face_scan.get(id).copied().unwrap_or((0, 0)),
                self.data.unassigned_faces.contains(id),
            ),
            _ => return (false, false),
        };
        (total > 0 && done >= total, unassigned)
    }

    fn header_row(&self, name: &'static str, count: Option<i64>) -> Row {
        Row {
            key: Key::Header(name),
            depth: 0,
            label: name.into(),
            count,
            has_children: true,
            source: None,
            dir: None,
            nav: None,
        }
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
                dir: None,
                nav: None,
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
                dir: None,
                nav: None,
            });
        }

        if self.problems[0] > 0 {
            rows.push(Row {
                key: Key::Problems(None), depth: 0, label: "Problem Files".into(),
                count: Some(self.problems[0]), has_children: true,
                source: Some(Source::Problems(None)), dir: None, nav: None,
            });
            if self.expanded.contains(&Key::Problems(None)) {
                for kind in pichouse::db::problems::Problem::ALL {
                    let count = self.problems[kind as usize];
                    if count > 0 {
                        rows.push(Row {
                            key: Key::Problems(Some(kind)), depth: 1, label: kind.label().into(),
                            count: Some(count), has_children: false,
                            source: Some(Source::Problems(Some(kind))), dir: None, nav: None,
                        });
                    }
                }
            }
        }

        if !d.unassigned.is_empty() {
            rows.push(self.header_row("New folders", Some(d.unassigned.len() as i64)));
            if self.expanded.contains(&Key::Header("New folders")) {
                self.push_nf(&d.nf_tree, 1, &mut rows);
            }
        }

        if d.total_style_faces > 0 {
            let mut r = self.header_row("Characters", Some(d.characters.len() as i64));
            r.nav = Some(FacesNav::Characters);
            rows.push(r);
            if self.expanded.contains(&Key::Header("Characters")) {
                self.push_people(true, 0, 1, &mut rows);
            }
        }
        if d.total_faces > 0 {
            let mut r = self.header_row("People", Some(d.persons.len() as i64));
            r.nav = Some(FacesNav::People);
            rows.push(r);
            if self.expanded.contains(&Key::Header("People")) {
                self.push_people(false, 0, 1, &mut rows);
            }
        }

        rows.push(self.header_row("Albums", None));
        if self.expanded.contains(&Key::Header("Albums")) {
            self.push_albums(0, 1, &mut rows);
        }

        if !d.immich_servers.is_empty() {
            rows.push(self.header_row("Immich", None));
            if self.expanded.contains(&Key::Header("Immich")) {
                for (sid, name) in &d.immich_servers {
                    let albums = self.immich_albums.get(sid);
                    rows.push(Row {
                        key: Key::ImmichServer(*sid),
                        depth: 1,
                        label: name.clone(),
                        count: albums.map(|a| a.len() as i64),
                        has_children: true,
                        source: None,
                        dir: None,
                        nav: None,
                    });
                    if !self.expanded.contains(&Key::ImmichServer(*sid)) {
                        continue;
                    }
                    rows.push(Row {
                        key: Key::ImmichTimeline(*sid),
                        depth: 2,
                        label: "Timeline".into(),
                        count: None,
                        has_children: false,
                        source: None,
                        dir: None,
                        nav: None,
                    });
                    for a in albums.into_iter().flatten() {
                        rows.push(Row {
                            key: Key::ImmichAlbum(*sid, a.id.clone()),
                            depth: 2,
                            label: a.name.clone(),
                            count: Some(a.asset_count),
                            has_children: false,
                            source: None,
                            dir: None,
                            nav: None,
                        });
                    }
                }
            }
        }

        rows.push(self.header_row("Virtual Albums", None));
        if self.expanded.contains(&Key::Header("Virtual Albums")) {
            self.push_valbums(0, 1, &mut rows);
        }

        if d.show_ignored {
            rows.push(self.header_row("Ignored", None));
            if self.expanded.contains(&Key::Header("Ignored")) {
                for (key, label, n, style) in [
                    (Key::IgnoredFaces, "Ignored Faces", d.ignored_faces, false),
                    (Key::IgnoredChars, "Ignored Characters", d.ignored_chars, true),
                ] {
                    rows.push(Row {
                        key,
                        depth: 1,
                        label: label.into(),
                        count: Some(n),
                        has_children: false,
                        source: Some(Source::Ignored(style)),
                        dir: None,
                        nav: None,
                    });
                }
            }
        }
        self.selection.retain_visible(&rows);
        self.rows = rows;
    }

    /// Push the groups and the members under a group (0 = the top level).
    /// `style` selects characters instead of persons.
    fn push_people(&self, style: bool, gid: i64, depth: usize, rows: &mut Vec<Row>) {
        let d = &self.data;
        let (groups, kids, members, grouped) = if style {
            (&d.char_groups, &d.char_group_kids, &d.char_group_members, &d.grouped_chars)
        } else {
            (&d.person_groups, &d.person_group_kids, &d.person_group_members, &d.grouped_persons)
        };
        for kid in kids.get(&gid).into_iter().flatten() {
            let Some(g) = groups.iter().find(|g| g.id == *kid) else { continue };
            let key = if style { Key::CharGroup(g.id) } else { Key::PersonGroup(g.id) };
            let has_children = kids.contains_key(&g.id) || members.get(&g.id).is_some_and(|m| !m.is_empty());
            rows.push(Row {
                key: key.clone(),
                depth,
                label: g.name.clone(),
                count: Some(members.get(&g.id).map_or(0, |m| m.len()) as i64),
                has_children,
                source: None,
                dir: None,
                nav: Some(if style {
                    FacesNav::CharGroup(g.id, g.name.clone())
                } else {
                    FacesNav::PersonGroup(g.id, g.name.clone())
                }),
            });
            if self.expanded.contains(&key) {
                self.push_people(style, g.id, depth + 1, rows);
            }
        }
        let list: Vec<(i64, String, i64)> = if style {
            d.characters.iter().map(|(c, n)| (c.id, c.name.clone(), *n)).collect()
        } else {
            d.persons.iter().map(|(p, n)| (p.id, p.name.clone(), *n)).collect()
        };
        let wanted: Option<&Vec<i64>> = (gid != 0).then(|| members.get(&gid)).flatten();
        for (id, name, n) in list {
            let show = match wanted {
                Some(m) => m.contains(&id),
                None => gid == 0 && !grouped.contains(&id),
            };
            if !show {
                continue;
            }
            rows.push(Row {
                key: if style { Key::Character(id) } else { Key::Person(id) },
                depth,
                label: name,
                count: Some(n),
                has_children: false,
                source: Some(if style { Source::Character(id) } else { Source::Person(id) }),
                dir: None,
                nav: None,
            });
        }
    }

    fn folder_row(&self, f: &Folder, depth: usize, has_children: bool) -> Row {
        Row {
            key: Key::Folder(f.id),
            depth,
            label: f.name.clone(),
            count: self.data.folder_counts.get(&f.id).copied(),
            has_children,
            source: Some(Source::Folder(f.id)),
            dir: None,
            nav: None,
        }
    }

    fn push_nf(&self, nodes: &[NfNode], depth: usize, rows: &mut Vec<Row>) {
        for n in nodes {
            let Some(key) = Key::parse(&n.id) else { continue };
            let has_children = !n.children.is_empty();
            let row = match &key {
                Key::Folder(fid) => match self.data.folders.get(fid) {
                    Some(f) => self.folder_row(f, depth, has_children),
                    None => continue,
                },
                _ => {
                    let label = if matches!(key, Key::NfParent(_)) {
                        self.data.nf_labels.get(&n.path).cloned().unwrap_or_else(|| "Library".into())
                    } else {
                        std::path::Path::new(&n.path)
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| n.path.clone())
                    };
                    Row {
                        key: key.clone(),
                        depth,
                        label,
                        count: None,
                        has_children,
                        source: None,
                        dir: matches!(key, Key::NfDir(_)).then(|| n.path.clone()),
                        nav: None,
                    }
                }
            };
            rows.push(row);
            if has_children && self.expanded.contains(&key) {
                self.push_nf(&n.children, depth + 1, rows);
            }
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
                dir: None,
                nav: None,
            });
            if has_children && self.expanded.contains(&key) {
                self.push_albums(*id, depth + 1, rows);
                if let Some(fs) = d.album_folders.get(id) {
                    for f in fs {
                        rows.push(self.folder_row(f, depth + 1, false));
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
                dir: None,
                nav: None,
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
        self.save_expansion();
        self.rebuild();
        cx.notify();
    }

    fn click(&mut self, ix: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        let mods = event.modifiers();
        self.selection.select(&self.rows, ix, mods.control, mods.shift);
        cx.notify();
        if row.key.group().is_some() && (mods.control || mods.shift) {
            return;
        }
        let key = row.key.clone();
        let label = row.label.clone();
        if let Key::ImmichTimeline(sid) = key {
            cx.emit(SidebarEvent::Immich(ImmichAction::Timeline(sid)));
        } else if let Key::ImmichAlbum(sid, uuid) = key.clone() {
            cx.emit(SidebarEvent::Immich(ImmichAction::Album(sid, uuid, label)));
        } else if let Some(nav) = row.nav.clone() {
            cx.emit(SidebarEvent::Faces(nav));
        } else if let Some(src) = row.source.clone() {
            cx.emit(SidebarEvent::Select(src, label));
        } else if let Some(path) = row.dir.clone() {
            cx.emit(SidebarEvent::ShowDir { path, unassigned_only: true, title: label });
        } else {
            self.toggle(ix, cx);
        }
    }

    // --- album operations ---

    fn album_name(&self, id: i64) -> String {
        self.data.albums.iter().find(|a| a.id == id).map(|a| a.name.clone()).unwrap_or_default()
    }

    fn valbum_name(&self, id: i64) -> String {
        self.data.valbums.iter().find(|a| a.id == id).map(|a| a.name.clone()).unwrap_or_default()
    }

    fn prompt_create_album(&mut self, parent: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let title = if parent != 0 { "New Sub-Album" } else { "New Album" };
        input_dialog(window, cx, title, "Create", String::new(), Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                match s.shared.lib.create_album(&name, parent) {
                    Ok(_) => {
                        if parent != 0 {
                            s.expand(Key::Album(parent));
                        }
                        s.changed(cx);
                    }
                    Err(e) => log::warn!("create album failed: {e}"),
                }
            });
        }));
    }

    fn prompt_rename_album(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let name = self.album_name(id);
        input_dialog(window, cx, "Rename Album", "Rename", name, Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.rename_album(id, &name);
                s.changed(cx);
            });
        }));
    }

    fn prompt_delete_album(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let text = format!(
            "Delete album \"{}\" and its sub-albums? Files on disk will remain unchanged. Folders with files return to New folders.",
            self.album_name(id)
        );
        confirm_dialog(window, cx, "Delete Album", text, "Delete", Rc::new(move |_, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.delete_album(id);
                s.changed(cx);
            });
        }));
    }

    fn prompt_create_valbum(&mut self, parent: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let title = if parent != 0 { "New Sub-Album" } else { "New Virtual Album" };
        input_dialog(window, cx, title, "Create", String::new(), Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                match s.shared.lib.create_virtual_album(&name, parent) {
                    Ok(_) => {
                        s.expand(Key::Header("Virtual Albums"));
                        if parent != 0 {
                            s.expand(Key::VAlbum(parent));
                        }
                        s.changed(cx);
                    }
                    Err(e) => log::warn!("create virtual album failed: {e}"),
                }
            });
        }));
    }

    pub fn set_immich_albums(&mut self, albums: HashMap<i64, Vec<pichouse::model::ImmichAlbum>>, cx: &mut Context<Self>) {
        self.immich_albums = albums;
        self.rebuild();
        cx.notify();
    }

    /// A change to persons, characters, or their groups.
    fn faces_changed(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        cx.emit(SidebarEvent::LibraryChanged);
        cx.emit(SidebarEvent::FacesChanged);
    }

    fn face_groups(&self, style: bool) -> (&Vec<GroupInfo>, &HashMap<i64, Vec<i64>>, &HashMap<i64, Vec<i64>>) {
        let d = &self.data;
        if style {
            (&d.char_groups, &d.char_group_kids, &d.char_group_members)
        } else {
            (&d.person_groups, &d.person_group_kids, &d.person_group_members)
        }
    }

    fn face_group_name(&self, style: bool, id: i64) -> String {
        self.face_groups(style).0.iter().find(|g| g.id == id).map(|g| g.name.clone()).unwrap_or_default()
    }

    fn owner_name(&self, style: bool, id: i64) -> String {
        if style {
            self.data.characters.iter().find(|(c, _)| c.id == id).map(|(c, _)| c.name.clone())
        } else {
            self.data.persons.iter().find(|(p, _)| p.id == id).map(|(p, _)| p.name.clone())
        }
        .unwrap_or_default()
    }

    /// All groups as (id, indented name), in tree order.
    fn group_paths(&self, style: bool) -> Vec<(i64, String)> {
        fn walk(s: &Sidebar, style: bool, parent: i64, depth: usize, out: &mut Vec<(i64, String)>) {
            if depth > 64 {
                return;
            }
            let (groups, kids, _) = s.face_groups(style);
            for &g in kids.get(&parent).into_iter().flatten() {
                let name = groups.iter().find(|x| x.id == g).map(|x| x.name.clone()).unwrap_or_default();
                out.push((g, format!("{}{name}", "    ".repeat(depth))));
                walk(s, style, g, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        walk(self, style, 0, 0, &mut out);
        out
    }

    /// The groups that hold a person or a character directly.
    fn groups_of(&self, style: bool, owner: i64) -> Vec<(i64, String)> {
        let (groups, _, members) = self.face_groups(style);
        let mut out: Vec<(i64, String)> = members
            .iter()
            .filter(|(_, m)| m.contains(&owner))
            .map(|(g, _)| (*g, groups.iter().find(|x| x.id == *g).map(|x| x.name.clone()).unwrap_or_default()))
            .collect();
        out.sort_by_key(|(_, n)| n.to_lowercase());
        out
    }

    fn prompt_create_face_group(&mut self, style: bool, parent: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let title = if parent == 0 { "New Group" } else { "New Sub-Group" };
        input_dialog(window, cx, title, "Create", String::new(), Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                let lib = &s.shared.lib;
                let r = if style { lib.create_character_group(&name, parent) } else { lib.create_person_group(&name, parent) };
                if let Err(e) = r {
                    log::warn!("sidebar: create group failed: {e}");
                }
                s.expand(Key::Header(if style { "Characters" } else { "People" }));
                if parent != 0 {
                    s.expand(if style { Key::CharGroup(parent) } else { Key::PersonGroup(parent) });
                }
                s.faces_changed(cx);
            });
        }));
    }

    fn prompt_rename_face_group(&mut self, style: bool, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let name = self.face_group_name(style, id);
        input_dialog(window, cx, "Rename Group", "Rename", name, Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                let lib = &s.shared.lib;
                let _ = if style { lib.rename_character_group(id, &name) } else { lib.rename_person_group(id, &name) };
                s.faces_changed(cx);
            });
        }));
    }

    fn prompt_delete_face_group(&mut self, style: bool, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let who = if style { "Characters" } else { "People" };
        let text = format!(
            "Delete group \"{}\"? {who} in it are not deleted. Sub-groups are also deleted.",
            self.face_group_name(style, id)
        );
        confirm_dialog(window, cx, "Delete Group", text, "Delete", Rc::new(move |_, cx| {
            let _ = sb.update(cx, |s, cx| {
                let lib = &s.shared.lib;
                let _ = if style { lib.delete_character_group(id) } else { lib.delete_person_group(id) };
                s.faces_changed(cx);
            });
        }));
    }

    fn prompt_rename_owner(&mut self, style: bool, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let title = if style { "Rename Character" } else { "Rename Person" };
        let name = self.owner_name(style, id);
        input_dialog(window, cx, title, "Rename", name, Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                let lib = &s.shared.lib;
                let _ = if style { lib.rename_character(id, &name) } else { lib.rename_person(id, &name) };
                s.faces_changed(cx);
            });
        }));
    }

    /// Delete a person or a character. With `ban`, the faces also record a
    /// rejection, so a regroup never gives them the same name again.
    fn prompt_delete_owner(&mut self, style: bool, id: i64, ban: bool, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let noun = if style { "character" } else { "person" };
        let name = self.owner_name(style, id);
        let text = if ban {
            format!("Delete {noun} \"{name}\" and ban its faces from it? The faces stay but lose the name. Photos on disk are not affected.")
        } else {
            format!("Delete {noun} \"{name}\"? The faces stay but lose the name. Photos on disk are not affected.")
        };
        let title = match (style, ban) {
            (false, false) => "Delete Person",
            (false, true) => "Delete and Ban Person",
            (true, false) => "Delete Character",
            (true, true) => "Delete and Ban Character",
        };
        confirm_dialog(window, cx, title, text, "Delete", Rc::new(move |_, cx| {
            let _ = sb.update(cx, |s, cx| {
                let lib = &s.shared.lib;
                let r = match (style, ban) {
                    (false, false) => lib.delete_person(id),
                    (false, true) => lib.delete_person_and_ban(id),
                    (true, false) => lib.delete_character(id),
                    (true, true) => lib.delete_character_and_ban(id),
                };
                if let Err(e) = r {
                    log::warn!("sidebar: delete failed: {e}");
                }
                s.faces_changed(cx);
            });
        }));
    }

    fn add_owner_to_group(&mut self, style: bool, owner: i64, group: i64, cx: &mut Context<Self>) {
        log::debug!("sidebar: add owner {owner} to group {group}, style = {style}");
        let lib = &self.shared.lib;
        let _ = if style { lib.add_character_to_group(owner, group) } else { lib.add_person_to_group(owner, group) };
        self.expand(if style { Key::CharGroup(group) } else { Key::PersonGroup(group) });
        self.faces_changed(cx);
    }

    fn remove_owner_from_group(&mut self, style: bool, owner: i64, group: i64, cx: &mut Context<Self>) {
        let lib = &self.shared.lib;
        let _ = if style { lib.remove_character_from_group(owner, group) } else { lib.remove_person_from_group(owner, group) };
        self.faces_changed(cx);
    }

    /// Move a group under `target`. Zero means the top level.
    fn reparent_face_group(&mut self, style: bool, src: i64, target: i64, cx: &mut Context<Self>) {
        if src == target {
            return;
        }
        let lib = &self.shared.lib;
        let r = if style { lib.set_character_group_parent(src, target) } else { lib.set_person_group_parent(src, target) };
        if let Err(e) = r {
            log::warn!("sidebar: move group failed: {e}");
        }
        if target != 0 {
            self.expand(if style { Key::CharGroup(target) } else { Key::PersonGroup(target) });
        }
        self.faces_changed(cx);
    }

    fn prompt_rename_valbum(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let name = self.valbum_name(id);
        input_dialog(window, cx, "Rename Album", "Rename", name, Rc::new(move |name, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.rename_virtual_album(id, &name);
                s.changed(cx);
            });
        }));
    }

    fn prompt_delete_valbum(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let text = format!("Delete virtual album \"{}\" and its sub-albums? Files on disk will remain unchanged.", self.valbum_name(id));
        confirm_dialog(window, cx, "Delete Album", text, "Delete", Rc::new(move |_, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.delete_virtual_album(id);
                s.changed(cx);
            });
        }));
    }

    fn prompt_clear_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let text = "Mark all current new files as not new? Files added later are new again.".to_string();
        confirm_dialog(window, cx, "Clear New Files", text, "Clear", Rc::new(move |_, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.clear_new_files();
                s.selection.keys.remove(&Key::NewFiles);
                s.changed(cx);
            });
        }));
    }

    fn prompt_clear_missing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sb = cx.entity().downgrade();
        let text = "Remove all missing files from the library? Files on disk are not touched.".to_string();
        confirm_dialog(window, cx, "Clear Missing Files", text, "Clear", Rc::new(move |window, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.delete_missing_photos();
                s.selection.keys.remove(&Key::Missing);
                s.changed(cx);
                s.offer_remove_empty(window, cx);
            });
        }));
    }

    /// Offer to remove the albums and folders that a cleanup emptied.
    fn offer_remove_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lib = &self.shared.lib;
        let n_albums = lib.empty_albums(true, false).map(|v| v.len()).unwrap_or(0);
        let n_folders = lib.empty_gone_folders().map(|v| v.len()).unwrap_or(0);
        if n_albums == 0 && n_folders == 0 {
            return;
        }
        let sb = cx.entity().downgrade();
        let text = format!(
            "Remove {n_albums} albums with no photos left and {n_folders} folders that are gone from disk? Files on disk are not touched."
        );
        confirm_dialog(window, cx, "Remove Empty Albums", text, "Remove", Rc::new(move |_, cx| {
            let _ = sb.update(cx, |s, cx| {
                let _ = s.shared.lib.delete_empty_albums_and_folders(true, false, true);
                s.changed(cx);
            });
        }));
    }

    fn set_squashed(&mut self, id: i64, squashed: bool, cx: &mut Context<Self>) {
        let _ = self.shared.lib.set_album_squashed(id, squashed);
        self.changed(cx);
    }

    fn set_kind(&mut self, id: i64, kind: AlbumKind, cx: &mut Context<Self>) {
        let _ = self.shared.lib.set_album_kind(id, kind as i64);
        self.reload(cx);
    }

    fn remove_from_album(&mut self, fid: i64, cx: &mut Context<Self>) {
        let _ = self.shared.lib.remove_folder_from_album(fid);
        self.changed(cx);
    }

    /// All albums as (id, "Parent / Child") pairs for the move menu.
    fn album_paths_for(&self, virtuals: bool) -> Vec<(i64, String)> {
        fn walk(kids: &HashMap<i64, Vec<i64>>, names: &HashMap<i64, &str>, parent: i64, prefix: &str, out: &mut Vec<(i64, String)>) {
            for id in kids.get(&parent).into_iter().flatten() {
                let Some(&label) = names.get(id) else { continue };
                let name = if prefix.is_empty() { label.to_owned() } else { format!("{prefix} / {label}") };
                out.push((*id, name.clone()));
                walk(kids, names, *id, &name, out);
            }
        }
        let d = &self.data;
        let (kids, names) = if virtuals {
            (&d.valbum_kids, d.valbums.iter().map(|a| (a.id, a.name.as_str())).collect())
        } else {
            (&d.album_kids, d.albums.iter().map(|a| (a.id, a.name.as_str())).collect())
        };
        let mut out = Vec::new();
        walk(kids, &names, 0, "", &mut out);
        out
    }

    // --- drag and drop ---

    fn drop_photos(&mut self, vid: i64, ids: &[i64], cx: &mut Context<Self>) {
        let _ = self.shared.lib.add_photos_to_virtual_album(vid, ids);
        self.changed(cx);
    }

    fn drop_nodes(&mut self, target: Target, keys: &[DragKey], cx: &mut Context<Self>) {
        if matches!(target, Target::Album(_) | Target::AlbumsRoot | Target::VAlbum(_) | Target::VRoot) {
            self.move_selection(keys, target, cx);
            return;
        }
        let [key] = keys else { return };
        match (target, key.clone()) {
            (Target::FaceGroup(ts, g), DragKey::Owner(s, id)) if ts == s => self.add_owner_to_group(s, id, g, cx),
            (Target::FaceGroup(ts, g), DragKey::FaceGroup(s, src)) if ts == s => self.reparent_face_group(s, src, g, cx),
            (Target::FaceRoot(ts), DragKey::FaceGroup(s, src)) if ts == s => self.reparent_face_group(s, src, 0, cx),
            _ => {}
        }
    }

    /// File folders and "New folders" nodes into an album. An unassigned
    /// folder takes its unassigned subfolders with it, as in the GTK sidebar.
    fn move_nodes(&mut self, nodes: &[DragKey], target: i64, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let d = &self.data;
        // A parent header files each child as a separate drop.
        let mut items: Vec<DragKey> = Vec::new();
        for n in nodes {
            match n {
                DragKey::NfParent(p) => {
                    let id = format!("{}{p}", nftree::NFPARENT_PREFIX);
                    if let Some(h) = NfNode::find(&d.nf_tree, &id) {
                        for c in &h.children {
                            match Key::parse(&c.id).and_then(|k| k.drag()) {
                                Some(k) => items.push(k),
                                None => {}
                            }
                        }
                    }
                }
                other => items.push(other.clone()),
            }
        }
        let mut bases: Vec<(String, bool)> = Vec::new();
        let mut flat: Vec<i64> = Vec::new();
        for it in &items {
            match it {
                DragKey::NfDir(p) => bases.push((p.clone(), false)),
                DragKey::Folder(fid) => match d.folders.get(fid) {
                    Some(f) if d.unassigned.contains(fid) => bases.push((f.path.clone(), true)),
                    Some(_) => flat.push(*fid),
                    None => {}
                },
                _ => {}
            }
        }
        bases.sort_by(|a, b| a.0.len().cmp(&b.0.len()));
        let mut kept: Vec<(String, bool)> = Vec::new();
        for (path, incl) in bases {
            let under = kept.iter().any(|(p, _)| {
                path != *p && path.starts_with(&format!("{}{}", p, std::path::MAIN_SEPARATOR))
            });
            if !under {
                kept.push((path, incl));
            }
        }
        for (base, incl) in kept {
            let prefix = format!("{}{}", base, std::path::MAIN_SEPARATOR);
            let mut group: Vec<(i64, String)> = d
                .unassigned
                .iter()
                .filter_map(|fid| d.folders.get(fid).map(|f| (*fid, f.path.clone())))
                .filter(|(_, p)| if incl { p == &base || p.starts_with(&prefix) } else { p.starts_with(&prefix) })
                .collect();
            group.sort_by(|a, b| a.1.cmp(&b.1));
            match group.len() {
                0 => {}
                1 if incl => flat.push(group.remove(0).0),
                _ => file_subtree_under_album(&lib, &base, &group, target),
            }
        }
        for fid in flat {
            let _ = lib.add_folder_to_album(fid, target);
        }
        self.expand(Key::Album(target));
        self.changed(cx);
    }

    // --- rendering ---

    fn stash_menu(
        sb: &WeakEntity<Sidebar>,
        menu: PopupMenu,
        scopes: Vec<FingerprintScope>,
    ) -> PopupMenu {
        let local = scopes.clone();
        let mut menu = menu.item(mi(sb, "Generate Stash fingerprints", move |_, _, cx| {
            cx.emit(SidebarEvent::GenerateFingerprints(local.clone()));
        }));
        for provider in [Provider::StashDb, Provider::FansDb] {
            let selected = scopes.clone();
            let retry = scopes.clone();
            menu = menu.item(mi(sb, format!("Identify via {}…", provider.name()), move |_, _, cx| {
                cx.emit(SidebarEvent::IdentifyVideos(provider, selected.clone(), LookupMode::Normal));
            })).item(mi(sb, format!("Retry {} lookups…", provider.name()), move |_, _, cx| {
                cx.emit(SidebarEvent::IdentifyVideos(provider, retry.clone(), LookupMode::Retry));
            }));
        }
        menu
    }

    fn row_menu(
        sb: WeakEntity<Sidebar>,
        key: Key,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(this) = sb.upgrade() else { return menu };
        let sidebar = this.read(cx);
        if sidebar.selection.keys.len() > 1 && sidebar.selection.keys.contains(&key) {
            return Self::selection_menu(sb, menu, window, cx);
        }
        let mut menu = menu;
        if let Some(scope) = key.fingerprint_scope() {
            menu = Self::stash_menu(&sb, menu, vec![scope]);
        }
        match key.clone() {
            Key::Header("Albums") | Key::Header("New folders") => {
                menu = menu.item(mi(&sb, "New Album…", |s, w, cx| s.prompt_create_album(0, w, cx)));
            }
            Key::Header("People") | Key::Header("Characters") => {
                let style = key == Key::Header("Characters");
                menu = menu.item(mi(&sb, "New Group…", move |s, w, cx| s.prompt_create_face_group(style, 0, w, cx)));
            }
            Key::Header("Ignored") => {}
            Key::Header("Immich") | Key::ImmichServer(_) => {
                menu = menu.item(mi(&sb, "Refresh Immich albums", |_, _, cx| {
                    cx.emit(SidebarEvent::Immich(ImmichAction::RefreshAlbums))
                }));
            }
            Key::ImmichTimeline(_) => {}
            Key::ImmichAlbum(sid, uuid) => {
                let name = this.read(cx).immich_albums.get(&sid).and_then(|v| v.iter().find(|a| a.id == uuid)).map(|a| a.name.clone()).unwrap_or_default();
                menu = menu.item(mi(&sb, "Copy to a local folder…", move |_, _, cx| {
                    cx.emit(SidebarEvent::Immich(ImmichAction::AlbumToLocal(sid, uuid.clone(), name.clone())))
                }));
            }
            Key::PersonGroup(id) | Key::CharGroup(id) => {
                let style = matches!(key, Key::CharGroup(_));
                menu = menu
                    .item(mi(&sb, "New Sub-Group…", move |s, w, cx| s.prompt_create_face_group(style, id, w, cx)))
                    .item(mi(&sb, "Rename Group…", move |s, w, cx| s.prompt_rename_face_group(style, id, w, cx)))
                    .item(mi(&sb, "Delete Group", move |s, w, cx| s.prompt_delete_face_group(style, id, w, cx)));
            }
            Key::Person(id) | Key::Character(id) => {
                let style = matches!(key, Key::Character(_));
                let noun = if style { "Character" } else { "Person" };
                menu = menu
                    .item(mi(&sb, format!("Rename {noun}…"), move |s, w, cx| s.prompt_rename_owner(style, id, w, cx)))
                    .item(mi(&sb, format!("Delete {noun}"), move |s, w, cx| s.prompt_delete_owner(style, id, false, w, cx)))
                    .item(mi(&sb, format!("Delete and Ban {noun}"), move |s, w, cx| {
                        s.prompt_delete_owner(style, id, true, w, cx)
                    }));
                let (all, member) = {
                    let s = this.read(cx);
                    (s.group_paths(style), s.groups_of(style, id))
                };
                if !all.is_empty() {
                    let sb2 = sb.clone();
                    menu = menu.submenu("Add to Group", window, cx, move |mut sub, _, _| {
                        for (gid, name) in &all {
                            let gid = *gid;
                            sub = sub.item(mi(&sb2, name.clone(), move |s, _, cx| s.add_owner_to_group(style, id, gid, cx)));
                        }
                        sub
                    });
                }
                if !member.is_empty() {
                    let sb2 = sb.clone();
                    menu = menu.submenu("Remove from Group", window, cx, move |mut sub, _, _| {
                        for (gid, name) in &member {
                            let gid = *gid;
                            sub = sub.item(mi(&sb2, name.clone(), move |s, _, cx| {
                                s.remove_owner_from_group(style, id, gid, cx)
                            }));
                        }
                        sub
                    });
                }
            }
            Key::IgnoredFaces | Key::IgnoredChars | Key::Problems(_) => {}
            Key::Header(_) => {
                menu = menu.item(mi(&sb, "New Virtual Album…", |s, w, cx| s.prompt_create_valbum(0, w, cx)));
            }
            Key::NewFiles => {
                menu = menu.item(mi(&sb, "Clear New Files…", |s, w, cx| s.prompt_clear_new(w, cx)));
            }
            Key::Missing => {
                menu = menu.item(mi(&sb, "Clear Missing Files…", |s, w, cx| s.prompt_clear_missing(w, cx)));
            }
            Key::VAlbum(id) => {
                menu = menu
                    .item(mi(&sb, "New Sub-Album…", move |s, w, cx| s.prompt_create_valbum(id, w, cx)))
                    .item(mi(&sb, "Rename Album…", move |s, w, cx| s.prompt_rename_valbum(id, w, cx)))
                    .item(mi(&sb, "Edit Rules…", move |s, w, cx| {
                        let me = cx.entity().downgrade();
                        let name = s.valbum_name(id);
                        crate::vrules::open_rules_editor(
                            s.shared.clone(),
                            id,
                            &name,
                            move |_, cx| {
                                let _ = me.update(cx, |s, cx| s.changed(cx));
                            },
                            w,
                            cx,
                        );
                    }))
                    .item(mi(&sb, "Delete Album", move |s, w, cx| s.prompt_delete_valbum(id, w, cx)));
            }
            Key::Album(id) => {
                let (squashed, kind) = {
                    let s = this.read(cx);
                    s.data.albums.iter().find(|a| a.id == id).map(|a| (a.squashed, a.kind)).unwrap_or((false, AlbumKind::Inherit))
                };
                menu = menu
                    .item(mi(&sb, "New Sub-Album…", move |s, w, cx| s.prompt_create_album(id, w, cx)))
                    .item(mi(&sb, "Rename Album…", move |s, w, cx| s.prompt_rename_album(id, w, cx)))
                    .item(mi(&sb, "Delete Album", move |s, w, cx| s.prompt_delete_album(id, w, cx)));
                menu = if squashed {
                    menu.item(mi(&sb, "Unsquash Album", move |s, _, cx| s.set_squashed(id, false, cx)))
                } else {
                    menu.item(mi(&sb, "Squash Album", move |s, _, cx| s.set_squashed(id, true, cx)))
                };
                let title = match kind {
                    AlbumKind::Photo => "Face type: Photo",
                    AlbumKind::Art => "Face type: Art",
                    AlbumKind::Inherit => "Face type: Inherit",
                };
                let sb2 = sb.clone();
                menu = menu.submenu(title, window, cx, move |sub, _, _| {
                    sub.item(mi(&sb2, "Inherit from parent", move |s, _, cx| s.set_kind(id, AlbumKind::Inherit, cx)))
                        .item(mi(&sb2, "Photo", move |s, _, cx| s.set_kind(id, AlbumKind::Photo, cx)))
                        .item(mi(&sb2, "Art", move |s, _, cx| s.set_kind(id, AlbumKind::Art, cx)))
                });
                menu = menu
                    .item(mi(&sb, "Scan faces in album", move |_, _, cx| {
                        cx.emit(SidebarEvent::ScanFaces { album: Some(id), folders: Vec::new(), rescan: false })
                    }))
                    .item(mi(&sb, "Rescan faces in album", move |_, _, cx| {
                        cx.emit(SidebarEvent::ScanFaces { album: Some(id), folders: Vec::new(), rescan: true })
                    }))
                    .item(mi(&sb, "Assign to Character (one-face photos)…", move |_, _, cx| {
                        cx.emit(SidebarEvent::QuickAssign { albums: vec![id], style: true })
                    }))
                    .item(mi(&sb, "Assign to Person (one-face photos)…", move |_, _, cx| {
                        cx.emit(SidebarEvent::QuickAssign { albums: vec![id], style: false })
                    }));
                if !this.read(cx).data.immich_servers.is_empty() {
                    let name = this.read(cx).album_name(id);
                    menu = menu.item(mi(&sb, "Upload to Immich…", move |_, _, cx| {
                        cx.emit(SidebarEvent::Immich(ImmichAction::UploadAlbum(id, name.clone())))
                    }));
                }
            }
            Key::Folder(_) | Key::NfDir(_) | Key::NfParent(_) => {
                if let Key::Folder(fid) = &key {
                    menu = Self::folder_album_menu(&sb, menu, vec![*fid]);
                }
                let drag = key.drag().unwrap();
                let albums = this.read(cx).album_paths_for(false);
                if albums.is_empty() {
                    menu = menu.item(mi(&sb, "New Album…", |s, w, cx| s.prompt_create_album(0, w, cx)));
                } else {
                    let sb2 = sb.clone();
                    let drag = drag.clone();
                    menu = menu.submenu("Move to Album", window, cx, move |mut sub, _, _| {
                        for (aid, name) in &albums {
                            let aid = *aid;
                            let drag = drag.clone();
                            sub = sub.item(mi(&sb2, name.clone(), move |s, _, cx| s.move_nodes(&[drag.clone()], aid, cx)));
                        }
                        sub
                    });
                }
                if let Key::Folder(fid) = key {
                    let (has_immich, linked, fname) = {
                        let s = this.read(cx);
                        (
                            !s.data.immich_servers.is_empty(),
                            s.data.immich_linked.contains(&fid),
                            s.data.folders.get(&fid).map(|f| f.name.clone()).unwrap_or_default(),
                        )
                    };
                    if has_immich {
                        let n1 = fname.clone();
                        let n2 = fname.clone();
                        menu = menu.item(mi(&sb, "Upload to Immich…", move |_, _, cx| {
                            cx.emit(SidebarEvent::Immich(ImmichAction::UploadFolder(fid, n1.clone())))
                        }));
                        if linked {
                            menu = menu
                                .item(mi(&sb, "Sync with Immich now", move |_, _, cx| {
                                    cx.emit(SidebarEvent::Immich(ImmichAction::SyncNow(fid)))
                                }))
                                .item(mi(&sb, "Stop syncing with Immich", move |s, _, cx| {
                                    let _ = s.shared.lib.delete_immich_folder_link(fid);
                                    s.changed(cx);
                                }));
                        } else {
                            menu = menu.item(mi(&sb, "Sync with Immich album…", move |_, _, cx| {
                                cx.emit(SidebarEvent::Immich(ImmichAction::SyncDialog(fid, n2.clone())))
                            }));
                        }
                    }
                    let in_album = !this.read(cx).data.unassigned.contains(&fid);
                    if in_album {
                        menu = menu.item(mi(&sb, "Remove from Album", move |s, _, cx| s.remove_from_album(fid, cx)));
                    }
                    menu = menu
                        .item(mi(&sb, "Scan all thumbnails (unfinished)", move |_, _, cx| {
                            cx.emit(SidebarEvent::EnrichFolder(fid))
                        }))
                        .item(mi(&sb, "Rescan all thumbnails (all)", move |_, _, cx| {
                            cx.emit(SidebarEvent::RescanFolder(fid))
                        }))
                        .item(mi(&sb, "Scan faces in folder", move |_, _, cx| {
                            cx.emit(SidebarEvent::ScanFaces { album: None, folders: vec![fid], rescan: false })
                        }))
                        .item(mi(&sb, "Rescan faces in folder", move |_, _, cx| {
                            cx.emit(SidebarEvent::ScanFaces { album: None, folders: vec![fid], rescan: true })
                        }));
                }
            }
        }
        menu
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let me = cx.entity().downgrade();
        let batch = (self.selection.keys.len() > 1).then(|| Rc::new(self.selection.roots(&self.rows)));
        range
            .map(|ix| {
                let row = &self.rows[ix];
                let sel = self.selection.keys.contains(&row.key);
                let is_header = matches!(row.key, Key::Header(_));
                let arrow = if !row.has_children {
                    ""
                } else if self.expanded.contains(&row.key) {
                    "▾"
                } else {
                    "▸"
                };
                let target = match &row.key {
                    Key::Album(i) => Some(Target::Album(*i)),
                    Key::Header("Albums") => Some(Target::AlbumsRoot),
                    Key::VAlbum(i) => Some(Target::VAlbum(*i)),
                    Key::Header("Virtual Albums") => Some(Target::VRoot),
                    Key::PersonGroup(i) => Some(Target::FaceGroup(false, *i)),
                    Key::CharGroup(i) => Some(Target::FaceGroup(true, *i)),
                    Key::Header("People") => Some(Target::FaceRoot(false)),
                    Key::Header("Characters") => Some(Target::FaceRoot(true)),
                    _ => None,
                };
                let is_valbum = matches!(target, Some(Target::VAlbum(_)));
                let vid = if let Some(Target::VAlbum(v)) = target { v } else { 0 };
                let drag = row.key.drag().map(|k| {
                    if let Some(keys) = batch.as_ref().filter(|_| sel) {
                        DraggedNode { keys: keys.clone(), label: format!("{} selected", self.selection.keys.len()) }
                    } else {
                        DraggedNode { keys: Rc::new(vec![k]), label: row.label.clone() }
                    }
                });
                let key = row.key.clone();
                let me = me.clone();
                let (scanned, unassigned) = self.face_badges(&row.key);
                div()
                    .id(("side", ix))
                    .h(px(ROW_H))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .pl(px(4.0 + row.depth as f32 * 14.0))
                    .pr(gpui_kit::component::scroll::Scrollbar::width() + px(4.0))
                    .text_sm()
                    .when(is_header, |d| d.font_weight(FontWeight::SEMIBOLD).mt_1())
                    .when(sel, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!sel, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .when_some(drag, |d, node| d.on_drag(node, |n, _, _, cx| cx.new(|_| n.clone())))
                    .when_some(target, |d, t| {
                        d.drag_over::<DraggedNode>(|s, _, _, _| s.bg(rgb(0x3a5a8a)))
                            .on_drop(cx.listener(move |this, n: &DraggedNode, _, cx| {
                                this.drop_nodes(t, &n.keys, cx)
                            }))
                    })
                    .when(is_valbum, |d| {
                        d.drag_over::<DraggedPhotos>(|s, _, _, _| s.bg(rgb(0x3a5a8a)))
                            .on_drop(cx.listener(move |this, p: &DraggedPhotos, _, cx| {
                                this.drop_photos(vid, &p.ids, cx)
                            }))
                    })
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| {
                        if let Some(row) = this.rows.get(ix) {
                            if !this.selection.keys.contains(&row.key) {
                                this.selection.select(&this.rows, ix, false, false);
                                cx.notify();
                            }
                        }
                    }))
                    .on_click(cx.listener(move |this, event, _, cx| this.click(ix, event, cx)))
                    .child(
                        div()
                            .id(("arrow", ix))
                            .w(px(14.0))
                            .flex_none()
                            .font_weight(FontWeight::NORMAL)
                            .text_color(rgb(0x999999))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle(ix, cx);
                            }))
                            .child(arrow),
                    )
                    .child(
                        Icon::new(row_icon(&row.key))
                            .size(px(14.0))
                            .flex_none()
                            .mr_1()
                            .text_color(rgb(0x999999)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(row.label.clone()),
                    )
                    .when(scanned, |d| d.child(side_badge(("scanbadge", ix), 0x33bf4c, "All photos are face-scanned")))
                    .when(unassigned, |d| d.child(side_badge(("ubadge", ix), 0x8cc8ff, "Has unassigned faces")))
                    .children(row.count.map(|n| {
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(0x888888))
                            .child(n.to_string())
                    }))
                    .context_menu(move |menu, window, cx| Sidebar::row_menu(me.clone(), key.clone(), menu, window, cx))
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for Sidebar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div().flex_none().p_1().child(
                    Button::new("new-album")
                        .label("New Album")
                        .on_click(cx.listener(|this, _, window, cx| this.prompt_create_album(0, window, cx))),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .py_1()
                    .relative()
                    .child(
                        uniform_list("sidebar", self.rows.len(), cx.processor(Self::render_rows))
                            .track_scroll(&self.scroll)
                            .size_full(),
                    )
                    .child(crate::smoothscroll::layer(&self.motion, &self.scroll))
                .child(gpui_kit::component::scroll::Scrollbar::vertical(&self.scroll)),
            )
    }
}

/// A small face badge after a sidebar row label.
fn side_badge(id: (&'static str, usize), color: u32, tip: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .mr_1()
        .text_xs()
        .text_color(rgb(color))
        .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
        .child("☺")
}

/// The icon of a sidebar row. It follows the GTK icons.
fn row_icon(key: &Key) -> gpui_kit::assets::IconName {
    use gpui_kit::assets::IconName as I;
    match key {
        Key::NewFiles => I::Inbox,
        Key::Missing | Key::Problems(_) => I::CircleAlert,
        Key::Header("Albums") | Key::Album(_) => I::Star,
        Key::Header("New folders") | Key::NfDir(_) | Key::NfParent(_) => I::FolderOpen,
        Key::Header("Virtual Albums") | Key::VAlbum(_) => I::GalleryVerticalEnd,
        Key::Header("People") | Key::Person(_) => I::User,
        Key::Header("Characters") | Key::Character(_) => I::CircleUser,
        Key::Header("Immich") | Key::ImmichServer(_) => I::HardDrive,
        Key::ImmichAlbum(..) => I::Network,
        Key::ImmichTimeline(_) => I::Calendar,
        Key::Header("Ignored") | Key::IgnoredFaces | Key::IgnoredChars => I::EyeOff,
        _ => I::Folder,
    }
}
