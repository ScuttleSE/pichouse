//! The main window: toolbar, sidebar, grid, status bar, and the viewer.

use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::bg::{Background, BgEvent};
use crate::grid::{Grid, GridEvent};
use crate::newfiles::{NewFilesEvent, NewFilesView};
use crate::settings::SettingsEvent;
use crate::editor::EditEvent;
use crate::charactersview::{CharactersView, CharactersViewEvent};
use crate::facesview::{FacesView, FacesViewEvent};
use crate::grid::Source;
use crate::sidebar::FacesNav;
use crate::properties::{Properties, PropertiesEvent};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::viewer::{Viewer, ViewerEvent};
use crate::facescan::{FaceScan, FaceScanEvent};
use crate::stylefacescan::{StyleFaceScan, StyleScanEvent};
use crate::aitag::{AiTagEvent, AiTagger};
use crate::dedup::{DedupEvent, DedupView};
use crate::ptrjobs::{PtrEvent, PtrJobs};
use crate::stashjobs::{StashEvent, StashJobs};
use crate::immich::{Immich, ImmichEvent, UploadSource, UploadTarget};
use crate::sidebar::ImmichAction;
use crate::Shared;

const DEFAULT_SIDEBAR: f32 = 300.0;
const DIVIDER: f32 = 6.0;
pub const PROPS_W: f32 = 300.0;

fn sidebar_width(preferred: f32, available: f32) -> f32 {
    // Reserve space for the center view. Keep the divider accessible in a narrow window.
    let max = (available - 200.).max(160.).min(available.max(DIVIDER));
    preferred.max(160.).min(max).round()
}

pub fn cell_for(size: i32) -> f32 {
    size as f32 + 8.0
}

pub struct Root {
    media_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    media_progress: String,
    shared: Arc<Shared>,
    sidebar: Entity<Sidebar>,
    sidebar_width: f32,
    resize_offset: Option<f32>,
    grid: Entity<Grid>,
    viewer: Entity<Viewer>,
    search: Entity<InputState>,
    bg: Entity<Background>,
    props: Entity<Properties>,
    props_visible: bool,
    newfiles: Entity<NewFilesView>,
    show_newfiles: bool,
    faces: Entity<FacesView>,
    chars: Entity<CharactersView>,
    /// The People (false) or Characters (true) view shows in the center.
    face_view: Option<bool>,
    /// The grid shows photos opened from this view. A Back button returns.
    back_to: Option<bool>,
    message: String,
    viewer_open: bool,
    title: String,
    active: usize,
    settings_win: Option<AnyWindowHandle>,
    face_scan: Entity<FaceScan>,
    style_scan: Entity<StyleFaceScan>,
    ai: Entity<AiTagger>,
    dedup: Entity<DedupView>,
    ptr: Entity<PtrJobs>,
    stash: Entity<StashJobs>,
    immich: Entity<Immich>,
    /// The duplicate results show in the center.
    show_dedup: bool,
    /// New library roots to enrich after the next reconcile.
    pending_enrich: Vec<String>,
    _subs: Vec<Subscription>,
}

impl Root {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::smoothscroll::load(&shared.lib);
        let sidebar = cx.new(|cx| Sidebar::new(shared.clone(), cx));
        let grid = cx.new(|cx| {
            let mut g = Grid::new(shared.clone(), cx);
            g.cell = cell_for(shared.prefs().active_size());
            g
        });
        let viewer = cx.new(|cx| Viewer::new(shared.clone(), cx));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search file names"));
        let bg = cx.new(|cx| Background::new(shared.clone(), cx));
        let props = cx.new(|cx| Properties::new(shared.clone(), window, cx));
        let editor = props.read(cx).editor.clone();
        let newfiles = cx.new(|cx| {
            let mut v = NewFilesView::new(shared.clone(), cx);
            v.cell = cell_for(shared.prefs().active_size());
            v
        });
        bg.update(cx, |b, cx| b.reconcile(false, false, cx));

        let faces = cx.new(|cx| FacesView::new(shared.clone(), window, cx));
        let chars = cx.new(|cx| CharactersView::new(shared.clone(), window, cx));
        let face_scan = cx.new(|cx| FaceScan::new(shared.clone(), cx));
        let style_scan = cx.new(|cx| StyleFaceScan::new(shared.clone(), cx));
        let ai = cx.new(|cx| AiTagger::new(shared.clone(), cx));
        let dedup = cx.new(|cx| DedupView::new(shared.clone(), cx));
        let ptr = cx.new(|cx| PtrJobs::new(shared.clone(), cx));
        let stash = cx.new(|cx| StashJobs::new(shared.clone(), cx));
        let immich = cx.new(|cx| Immich::new(shared.clone(), cx));
        immich.update(cx, |i, cx| {
            i.refresh_albums(cx);
            i.sync_all_down(cx);
        });
        let problems = shared.lib.watch_problems();
        cx.spawn(async move |this, cx| {
            while problems.recv().await.is_ok() {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let _ = problems.try_recv();
                if this.update(cx, |r, cx| {
                    r.sidebar.update(cx, |s, cx| s.refresh_problems(cx));
                    r.props.update(cx, |p, cx| p.refresh_problems(cx));
                    r.grid.update(cx, |g, cx| {
                        if matches!(g.source, Some(Source::Problems(_))) { g.reload(cx); }
                    });
                }).is_err() { break }
            }
        }).detach();
        let changes = crate::watcher::start(shared.lib.clone());
        cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                let ok = this.update(cx, |this, cx| {
                    this.bg.read(cx).probe_videos();
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                    this.grid.update(cx, |g, cx| g.reload(cx));
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
        let subs = vec![
            cx.subscribe(&face_scan, |this, _, ev: &FaceScanEvent, cx| match ev {
                FaceScanEvent::Status(m) => this.set_message(m.clone(), cx),
                FaceScanEvent::Refresh | FaceScanEvent::Done => this.faces_changed(cx),
                FaceScanEvent::NewCounts(c) => {
                    let c = c.clone();
                    this.faces.update(cx, |v, cx| v.set_new_counts(c, cx));
                }
            }),
            cx.subscribe(&ai, |this, _, ev: &AiTagEvent, cx| match ev {
                AiTagEvent::Status(m) => this.set_message(m.clone(), cx),
                AiTagEvent::Refresh | AiTagEvent::Done => this.tags_changed(cx),
            }),
            cx.subscribe(&immich, |this, im, ev: &ImmichEvent, cx| match ev {
                ImmichEvent::Status(m) => this.set_message(m.clone(), cx),
                ImmichEvent::LibraryChanged => {
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                    this.grid.update(cx, |g, cx| g.reload(cx));
                }
                ImmichEvent::AlbumsChanged => {
                    let albums = im.read(cx).albums().clone();
                    this.sidebar.update(cx, |s, cx| s.set_immich_albums(albums, cx));
                }
                ImmichEvent::Assets { title, photos } => {
                    let (title, photos) = (title.clone(), photos.clone());
                    this.show_dedup = false;
                    this.face_view = None;
                    this.show_newfiles = false;
                    this.back_to = None;
                    this.title = title.clone();
                    this.grid.update(cx, |g, cx| g.show_remote(title, photos, cx));
                    cx.notify();
                }
                ImmichEvent::Done => cx.notify(),
            }),
            cx.subscribe(&ptr, |this, _, ev: &PtrEvent, cx| match ev {
                PtrEvent::Status(m) => this.set_message(m.clone(), cx),
                PtrEvent::Done => cx.notify(),
            }),
            cx.subscribe(&stash, |this, _, ev: &StashEvent, cx| match ev {
                StashEvent::Status(m) => this.set_message(m.clone(), cx),
                StashEvent::Done => {
                    this.grid.update(cx, |g, cx| g.refresh_stash_matches(cx));
                    this.props.update(cx, |p, cx| p.refresh_stash_match(cx));
                    cx.notify();
                }
            }),
            cx.subscribe_in(&dedup, window, |this, _, ev: &DedupEvent, window, cx| match ev {
                DedupEvent::Status(m) => this.set_message(m.clone(), cx),
                DedupEvent::Show => {
                    this.close_viewer(window, cx);
                    this.face_view = None;
                    this.show_newfiles = false;
                    this.show_dedup = true;
                    this.title = "Duplicates".into();
                    cx.notify();
                }
                DedupEvent::Close => {
                    this.show_dedup = false;
                    this.grid.update(cx, |g, cx| g.reload(cx));
                    cx.notify();
                }
                DedupEvent::LibraryChanged => {
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                    this.grid.update(cx, |g, cx| g.reload(cx));
                }
            }),
            cx.subscribe(&style_scan, |this, _, ev: &StyleScanEvent, cx| match ev {
                StyleScanEvent::Status(m) => this.set_message(m.clone(), cx),
                StyleScanEvent::Refresh | StyleScanEvent::Done => this.faces_changed(cx),
            }),
            cx.subscribe_in(&faces, window, |this, _, ev: &FacesViewEvent, _, cx| match ev {
                FacesViewEvent::OpenPerson(id, name) => this.open_face_source(Source::Person(*id), name, false, cx),
                FacesViewEvent::OpenCluster(id, name) => this.open_face_source(Source::Cluster(*id), name, false, cx),
                FacesViewEvent::LibraryChanged => this.sidebar.update(cx, |s, cx| s.reload(cx)),
                FacesViewEvent::Status(m) => {
                    this.message = m.clone();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&chars, window, |this, _, ev: &CharactersViewEvent, _, cx| match ev {
                CharactersViewEvent::OpenCharacter(id, name) => this.open_face_source(Source::Character(*id), name, true, cx),
                CharactersViewEvent::OpenStyleCluster(id, name) => {
                    this.open_face_source(Source::StyleCluster(*id), name, true, cx)
                }
                CharactersViewEvent::LibraryChanged => this.sidebar.update(cx, |s, cx| s.reload(cx)),
                CharactersViewEvent::Status(m) => {
                    this.message = m.clone();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&sidebar, window, |this, _, ev: &SidebarEvent, window, cx| match ev {
                SidebarEvent::Status(text) => this.set_message(text.clone(), cx),
                SidebarEvent::GenerateFingerprints(scopes) => {
                    this.stash.update(cx, |s, cx| s.generate_fingerprints(scopes.clone(), cx));
                }
                SidebarEvent::IdentifyVideos(scopes, mode) => {
                    this.stash.update(cx, |s, cx| s.backfill_remaining(scopes.clone(), *mode, window, cx));
                }
                SidebarEvent::Select(src, name) => {
                    this.show_dedup = false;
                    this.title = name.clone();
                    this.face_view = None;
                    this.back_to = None;
                    this.close_viewer(window, cx);
                    this.show_newfiles = *src == crate::grid::Source::NewFiles;
                    if this.show_newfiles {
                        this.grid.update(cx, |g, _| g.cancel_posters());
                        let filter = this.grid.read(cx).filter.clone();
                        this.newfiles.update(cx, |v, cx| {
                            v.set_filter(filter, cx);
                            v.reload(cx);
                        });
                        cx.notify();
                        return;
                    }
                    this.newfiles.update(cx, |v, _| v.cancel_posters());
                    this.grid.update(cx, |g, cx| g.show(src.clone(), cx));
                    let f = this.grid.read(cx).focus.clone();
                    f.focus(window, cx);
                }
                SidebarEvent::ShowDir { path, unassigned_only, title } => {
                    this.show_dedup = false;
                    this.title = title.clone();
                    this.close_viewer(window, cx);
                    this.show_newfiles = false;
                    this.face_view = None;
                    this.back_to = None;
                    let src = crate::grid::Source::UnderDir(path.clone(), *unassigned_only);
                    this.grid.update(cx, |g, cx| g.show(src, cx));
                }
                SidebarEvent::Faces(nav) => {
                    this.show_dedup = false;
                    this.close_viewer(window, cx);
                    this.show_newfiles = false;
                    this.back_to = None;
                    match nav.clone() {
                        FacesNav::People => {
                            this.title = "People".into();
                            this.face_view = Some(false);
                            this.faces.update(cx, |v, cx| v.show_top(cx));
                        }
                        FacesNav::PersonGroup(gid, name) => {
                            this.title = name;
                            this.face_view = Some(false);
                            this.faces.update(cx, |v, cx| v.show_group(gid, cx));
                        }
                        FacesNav::Characters => {
                            this.title = "Characters".into();
                            this.face_view = Some(true);
                            this.chars.update(cx, |v, cx| v.show_top(cx));
                        }
                        FacesNav::CharGroup(gid, name) => {
                            this.title = name;
                            this.face_view = Some(true);
                            this.chars.update(cx, |v, cx| v.show_group(gid, cx));
                        }
                    }
                    cx.notify();
                }
                SidebarEvent::ScanFaces { album, folders, rescan } => {
                    this.scan_faces_in(*album, folders.clone(), *rescan, cx);
                }
                SidebarEvent::QuickAssign { albums, style } => {
                    let (albums, style) = (albums.clone(), *style);
                    let lib = this.shared.lib.clone();
                    let work = cx.background_executor().spawn(async move {
                        let mut seen = std::collections::HashSet::new();
                        albums.into_iter().flat_map(|id| lib.photos_in_album_tree(id).unwrap_or_default())
                            .filter(|p| !p.is_video && seen.insert(p.id)).map(|p| p.id).collect::<Vec<i64>>()
                    });
                    cx.spawn_in(window, async move |this, cx| {
                        let ids = work.await;
                        let _ = this.update_in(cx, |this, window, cx| {
                            let grid = this.grid.downgrade();
                            crate::gridmenu_faces::quick_assign_ids(grid, this.shared.clone(), ids, style, window, cx);
                        });
                    })
                    .detach();
                }
                SidebarEvent::Immich(a) => this.immich_action(a.clone(), window, cx),
                SidebarEvent::FacesChanged => {
                    this.faces.update(cx, |v, cx| v.reload(cx));
                    this.chars.update(cx, |v, cx| v.reload(cx));
                }
                SidebarEvent::LibraryChanged => {
                    this.grid.update(cx, |g, cx| g.reload(cx));
                }
                SidebarEvent::EnrichFolder(fid) => {
                    let fid = *fid;
                    this.bg.update(cx, |b, _| b.enqueue_folder(fid));
                }
                SidebarEvent::RescanFolder(fid) => {
                    let fid = *fid;
                    this.bg.update(cx, |b, _| b.rescan_folder(fid));
                }
            }),
            cx.subscribe_in(&grid, window, |this, _, ev: &GridEvent, window, cx| match ev {
                GridEvent::Open(list, ix) => {
                    if *ix >= list.len() { return; }
                    this.viewer.update(cx, |v, cx| v.open(list.clone(), *ix, window, cx));
                    this.viewer_open = true;
                    let f = this.viewer.read(cx).focus.clone();
                    f.focus(window, cx);
                    cx.notify();
                }
                GridEvent::FilterChanged => {
                    if this.show_newfiles {
                        let filter = this.grid.read(cx).filter.clone();
                        this.newfiles.update(cx, |v, cx| v.set_filter(filter, cx));
                    }
                    cx.notify();
                }
                GridEvent::Changed => {
                    if this.show_newfiles || this.viewer_open { return; }
                    let sel = this.grid.read(cx).selected_photos();
                    this.props.update(cx, |p, cx| p.set_photos(sel, window, cx));
                    cx.notify();
                }
                GridEvent::ShowFolder(fid) => {
                    let fid = *fid;
                    log::debug!("root: show folder {fid}");
                    if let Ok(Some(f)) = this.shared.lib.folder_by_id(fid) {
                        this.title = f.name.clone();
                    }
                    this.grid.update(cx, |g, cx| g.show(crate::grid::Source::Folder(fid), cx));
                }
                GridEvent::TagsChanged => {
                    let sel = this.grid.read(cx).selected_photos();
                    this.props.update(cx, |p, cx| p.set_photos(sel, window, cx));
                }
                GridEvent::LibraryChanged => {
                    log::debug!("root: library changed, reload sidebar");
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                }
                GridEvent::Status(m) => {
                    this.message = m.clone();
                    cx.notify();
                }
                GridEvent::Regroup(style) => {
                    use crate::settings::FaceJob;
                    this.run_face_job(if *style { FaceJob::StyleRegroup } else { FaceJob::Regroup }, cx);
                }
                GridEvent::NeedEnrich(ids) => {
                    let ids = ids.clone();
                    this.bg.update(cx, |b, _| b.enqueue_visible(ids));
                }
            }),
            cx.subscribe_in(&viewer, window, |this, _, ev: &ViewerEvent, window, cx| match ev {
                ViewerEvent::Layout => cx.notify(),
                ViewerEvent::SavedFrame(id) => {
                    this.bg.update(cx, |b, _| b.enqueue_visible(vec![*id]));
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                    this.grid.update(cx, |g, cx| g.reload(cx));
                }
                ViewerEvent::Close => this.close_viewer(window, cx),
                ViewerEvent::Rotate(id) => {
                    let id = *id;
                    this.grid.update(cx, |g, cx| g.rotate(&[id], window, cx));
                }
                ViewerEvent::Current(p) => {
                    if this.viewer.read(cx).is_slideshow() {
                        return;
                    }
                    let p = p.clone();
                    this.props.update(cx, |pr, cx| pr.set_photos(vec![p], window, cx));
                }
                ViewerEvent::FacesChanged => {
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                    this.grid.update(cx, |g, cx| g.reload(cx));
                }
                ViewerEvent::CropDone(c) => {
                    let c = *c;
                    let ed = this.props.read(cx).editor.clone();
                    ed.update(cx, |e, cx| e.set_crop(c, cx));
                }
            }),
            cx.subscribe_in(&newfiles, window, |this, _, ev: &NewFilesEvent, window, cx| match ev {
                NewFilesEvent::Open(list, ix) => {
                    if *ix >= list.len() { return; }
                    this.viewer.update(cx, |v, cx| v.open(list.clone(), *ix, window, cx));
                    this.viewer_open = true;
                    let f = this.viewer.read(cx).focus.clone();
                    f.focus(window, cx);
                    cx.notify();
                }
                NewFilesEvent::SelectionChanged(sel) => {
                    if !this.show_newfiles || this.viewer_open { return; }
                    let sel = sel.clone();
                    this.props.update(cx, |p, cx| p.set_photos(sel, window, cx));
                    cx.notify();
                }
                NewFilesEvent::LibraryChanged => {
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                }
            }),
            cx.subscribe_in(&editor, window, |this, _, ev: &EditEvent, window, cx| match ev {
                EditEvent::Changed(id) => {
                    let id = *id;
                    this.viewer.update(cx, |v, cx| v.reload(id, window, cx));
                    this.grid.update(cx, |g, cx| g.edit_changed(id, window, cx));
                }
                EditEvent::CropMode(on, rect) => {
                    let (on, rect) = (*on, *rect);
                    this.viewer.update(cx, |v, cx| v.set_crop_mode(on, rect, window, cx));
                }
                EditEvent::ShowOriginal(on) => {
                    let on = *on;
                    this.viewer.update(cx, |v, cx| v.set_original(on, window, cx));
                }
                EditEvent::Export(p) => {
                    crate::export::export_photos(this.shared.clone(), vec![p.clone()], window, cx);
                }
            }),
            cx.subscribe_in(&props, window, |this, _, ev: &PropertiesEvent, _, cx| match ev {
                PropertiesEvent::TagsChanged => {
                    this.grid.update(cx, |g, cx| g.refresh_tag_state(cx));
                }
            }),
            cx.subscribe_in(&bg, window, |this, _, ev: &BgEvent, _, cx| match ev {
                BgEvent::PhotosChanged => {
                    this.grid.update(cx, |g, cx| g.reload(cx));
                    if this.show_newfiles {
                        this.newfiles.update(cx, |v, cx| v.reload(cx));
                    }
                }
                BgEvent::LibraryChanged => {
                    for p in std::mem::take(&mut this.pending_enrich) {
                        this.enrich_root(&p, cx);
                    }
                    this.sidebar.update(cx, |s, cx| s.reload(cx));
                    this.grid.update(cx, |g, cx| g.reload(cx));
                }
                BgEvent::Status(m) => {
                    this.message = m.clone();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&search, window, |this, state, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = state.read(cx).value().to_string();
                    this.grid.update(cx, |g, cx| g.set_filter(&text, cx));
                }
            }),
        ];
        let active = shared.prefs().active;
        let shared_props_visible = shared.prefs().props_visible;
        let sidebar_width = shared.lib.get_setting(pichouse::prefs::KEY_SIDEBAR_WIDTH, "")
            .ok().and_then(|s| s.parse::<u32>().ok()).map_or(DEFAULT_SIDEBAR, |w| w as f32);
        Root {
            media_cancel: None,
            media_progress: String::new(),
            shared,
            sidebar,
            sidebar_width,
            resize_offset: None,
            grid,
            viewer,
            search,
            bg,
            props,
            newfiles,
            show_newfiles: false,
            faces,
            chars,
            face_view: None,
            back_to: None,
            props_visible: shared_props_visible,
            message: String::new(),
            viewer_open: false,
            title: String::new(),
            active,
            settings_win: None,
            face_scan,
            style_scan,
            ai,
            dedup,
            ptr,
            stash,
            immich,
            show_dedup: false,
            pending_enrich: Vec::new(),
            _subs: subs,
        }
    }

    /// Show the photos of a face group in the grid, with a Back button.
    fn open_face_source(&mut self, src: Source, name: &str, style: bool, cx: &mut Context<Self>) {
        self.title = name.to_string();
        self.face_view = None;
        self.back_to = Some(style);
        self.grid.update(cx, |g, cx| g.show(src, cx));
        cx.notify();
    }

    /// Return from the photos of a face group to its view. Keep the scope.
    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(style) = self.back_to.take() else { return };
        self.close_viewer(window, cx);
        self.face_view = Some(style);
        self.title = if style { "Characters" } else { "People" }.into();
        if style {
            self.chars.update(cx, |v, cx| v.reload(cx));
        } else {
            self.faces.update(cx, |v, cx| v.reload(cx));
        }
        cx.notify();
    }

    fn finish_resize(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.resize_offset.take().is_some() {
            if let Err(e) = self.shared.lib.set_setting(pichouse::prefs::KEY_SIDEBAR_WIDTH, &self.sidebar_width.to_string()) {
                log::warn!("Cannot save sidebar width: {e}");
            }
            cx.notify();
        }
    }

    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.viewer_open {
            return;
        }
        self.viewer_open = false;
        self.viewer.update(cx, |v, cx| v.close(window, cx));
        let sel = if self.show_newfiles {
            self.newfiles.read(cx).selected_photos()
        } else {
            self.grid.read(cx).selected_photos()
        };
        self.props.update(cx, |p, cx| p.set_photos(sel, window, cx));
        let f = self.grid.read(cx).focus.clone();
        f.focus(window, cx);
        cx.notify();
    }

    fn set_size(&mut self, active: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&size) = self.shared.prefs().sizes.get(active) else { return };
        if active == self.active {
            return;
        }
        self.active = active;
        self.shared.gen.set_size(size);
        let _ = self
            .shared
            .lib
            .set_setting(pichouse::prefs::KEY_THUMB_ACTIVE, &active.to_string());
        self.grid.update(cx, |g, cx| g.set_cell(cell_for(size), window, cx));
        self.newfiles.update(cx, |v, cx| {
            v.cell = cell_for(size);
            cx.notify();
        });
        cx.notify();
    }

    /// Play the selection (two or more photos) or the whole view.
    fn play_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut list = if self.show_newfiles {
            let v = self.newfiles.read(cx);
            let sel = v.selected_photos();
            if sel.len() > 1 { sel } else { v.visible_photos() }
        } else {
            let g = self.grid.read(cx);
            let sel = g.selected_photos();
            if sel.len() > 1 { sel } else { g.visible_photos() }
        };
        list.retain(|p| !p.is_video);
        if list.is_empty() {
            self.message = "Nothing to play. Open a folder or album first.".into();
            cx.notify();
            return;
        }
        self.viewer.update(cx, |v, cx| {
            v.open(list, 0, window, cx);
            v.start_slideshow(window, cx);
        });
        self.viewer_open = true;
        let f = self.viewer.read(cx).focus.clone();
        f.focus(window, cx);
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(h) = self.settings_win {
            if h.update(cx, |_, w, _| w.activate_window()).is_ok() {
                return;
            }
        }
        let main = window.window_handle();
        let task = crate::settings::open(self.shared.clone(), cx);
        cx.spawn(async move |this, cx| {
            let (handle, view) = match task.await {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("root: cannot open settings: {e}");
                    return;
                }
            };
            let _ = main.update(cx, |_, window, app| {
                this.update(app, |root, cx| {
                    root.settings_win = Some(handle);
                    cx.subscribe_in(&view, window, |root, _, ev: &SettingsEvent, window, cx| {
                        root.on_settings(ev, window, cx)
                    })
                    .detach();
                })
            });
        })
        .detach();
    }

    fn on_settings(&mut self, ev: &SettingsEvent, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("root: settings event {ev:?}");
        match ev {
            SettingsEvent::GridChanged => {
                crate::smoothscroll::load(&self.shared.lib);
                self.newfiles.update(cx, |_, cx| cx.notify());
                self.grid.update(cx, |g, cx| g.reload_settings(cx));
            }
            SettingsEvent::PrefsChanged => {
                self.shared.reload_prefs();
                let (active, size, save_all, sizes) = {
                    let p = self.shared.prefs();
                    (p.active, p.active_size(), p.save_all_sizes, p.sizes.clone())
                };
                self.active = active;
                self.shared.gen.set_size(size);
                if save_all {
                    self.shared.gen.set_all_sizes(&sizes);
                }
                self.grid.update(cx, |g, cx| g.set_cell(cell_for(size), window, cx));
                self.newfiles.update(cx, |v, cx| {
                    v.cell = cell_for(size);
                    cx.notify();
                });
                self.sidebar.update(cx, |s, cx| s.reload(cx));
                cx.notify();
            }
            SettingsEvent::LibraryChanged => {
                self.sidebar.update(cx, |s, cx| s.reload(cx));
                self.grid.update(cx, |g, cx| g.reload(cx));
                self.bg.update(cx, |b, cx| b.reconcile(true, false, cx));
            }
            SettingsEvent::Status(m) => {
                self.message = m.clone();
                cx.notify();
            }
            SettingsEvent::FaceJob(job) => self.run_face_job(*job, cx),
            SettingsEvent::ImmichTest(url, key) => {
                let (url, key) = (url.clone(), key.clone());
                self.immich.update(cx, |i, cx| i.test_connection(url, key, cx));
            }
            SettingsEvent::PtrRefresh => self.ptr.update(cx, |p, cx| p.refresh(cx)),
            SettingsEvent::PtrMove(dir) => {
                let dir = dir.clone();
                self.ptr.update(cx, |p, cx| p.move_to(dir, cx));
            }
            SettingsEvent::EnrichRoot { path, after_reconcile } => {
                if *after_reconcile {
                    self.pending_enrich.push(path.clone());
                } else {
                    self.enrich_root(path, cx);
                }
            }
        }
    }

    pub fn run_face_job(&mut self, job: crate::settings::FaceJob, cx: &mut Context<Self>) {
        use crate::settings::FaceJob;
        log::debug!("root: face job {job:?}");
        match job {
            FaceJob::Download => self.face_scan.update(cx, |s, cx| s.download_models(cx)),
            FaceJob::Scan => self.face_scan.update(cx, |s, cx| s.scan(false, cx)),
            FaceJob::Regroup => self.face_scan.update(cx, |s, cx| s.regroup(cx)),
            FaceJob::StyleDownload => self.style_scan.update(cx, |s, cx| s.download_models(cx)),
            FaceJob::StyleScan => self.style_scan.update(cx, |s, cx| s.scan(false, cx)),
            FaceJob::StyleRegroup => self.style_scan.update(cx, |s, cx| s.regroup(cx)),
            FaceJob::StyleFullRegroup => self.style_scan.update(cx, |s, cx| s.full_regroup(cx)),
        }
        cx.notify();
    }

    /// Scan the faces of an album or of folders. An album uses its face type
    /// (Photo or Art). Folders use the face type of their albums. Photos
    /// without thumbnails get them first.
    fn scan_faces_in(&mut self, album: Option<i64>, folders: Vec<i64>, rescan: bool, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        log::debug!("root: scan faces album = {album:?} folders = {folders:?} rescan = {rescan}");
        let split = cx.background_executor().spawn({
            let lib = lib.clone();
            async move {
                match album {
                    Some(aid) => {
                        let f = lib.folders_under_album(aid).unwrap_or_default();
                        if lib.album_effective_kind(aid).unwrap_or(1) == 2 {
                            (Vec::new(), f)
                        } else {
                            (f, Vec::new())
                        }
                    }
                    None => {
                        let art = lib.art_folder_ids().unwrap_or_default();
                        folders.into_iter().filter(|f| *f != 0).partition(|f| !art.contains(f))
                    }
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let (photo, art): (Vec<i64>, Vec<i64>) = split.await;
            if photo.is_empty() && art.is_empty() {
                let _ = this.update(cx, |this, cx| {
                    this.set_message("This album has no folders to scan. Add folders to the album first.".into(), cx)
                });
                return;
            }
            for (style, folders) in [(false, photo), (true, art)] {
                if folders.is_empty() {
                    continue;
                }
                let ready = this.update(cx, |this, cx| this.face_scan_ready(style, cx)).unwrap_or(false);
                if !ready {
                    continue;
                }
                // Make the missing thumbnails first. The scan reads them.
                let lib2 = lib.clone();
                let f2 = folders.clone();
                let needs = cx
                    .background_executor()
                    .spawn(async move {
                        if rescan {
                            let _ = if style { lib2.clear_style_face_scan_in(&f2) } else { lib2.clear_face_scan_in(&f2) };
                        }
                        lib2.photos_needing_enrichment_in(&f2).unwrap_or_default()
                    })
                    .await;
                if !needs.is_empty() {
                    let n = needs.len();
                    let _ = this.update(cx, |this, cx| {
                        this.bg.update(cx, |b, _| b.enqueue_visible(needs));
                        this.set_message(format!("Generating thumbnails for {n} photos before the face scan…"), cx);
                    });
                    loop {
                        cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                        let lib2 = lib.clone();
                        let f2 = folders.clone();
                        let left = cx
                            .background_executor()
                            .spawn(async move { lib2.photos_needing_enrichment_in(&f2).map(|v| v.len()).unwrap_or(0) })
                            .await;
                        if left == 0 {
                            break;
                        }
                    }
                }
                let lib2 = lib.clone();
                let ids = cx
                    .background_executor()
                    .spawn(async move {
                        if style {
                            lib2.photos_needing_style_face_scan_in(&folders, 100_000)
                        } else {
                            lib2.photos_needing_face_scan_in(&folders, 100_000)
                        }
                        .unwrap_or_default()
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if ids.is_empty() {
                        this.set_message("No photos here need a face scan.".into(), cx);
                    } else if style {
                        this.style_scan.update(cx, |s, cx| s.run(ids, cx));
                    } else {
                        this.face_scan.update(cx, |s, cx| s.run(ids, cx));
                    }
                });
            }
        })
        .detach();
    }

    /// Check that a face system is on, has its models, and is idle. Show
    /// the reason in the status bar when it is not ready.
    fn face_scan_ready(&mut self, style: bool, cx: &mut Context<Self>) -> bool {
        let lib = &self.shared.lib;
        let (enabled, ready, running, name) = if style {
            let c = pichouse::prefs::load_styleface_config(lib);
            (c.enabled, c.models_ready(), self.style_scan.read(cx).is_running(), "Stylised face detection")
        } else {
            let c = pichouse::prefs::load_face_config(lib);
            (c.enabled, c.models_ready(), self.face_scan.read(cx).is_running(), "Face detection")
        };
        let why = if !enabled {
            Some(format!("{name} is off. Turn it on in Settings."))
        } else if !ready {
            Some(format!("{name}: the models are not downloaded. Download them in Settings."))
        } else if running {
            Some(format!("{name}: a scan is already running."))
        } else {
            None
        };
        match why {
            Some(m) => {
                self.set_message(m, cx);
                false
            }
            None => true,
        }
    }

    /// Tags changed outside the grid. Reload the tag icons and the
    /// properties panel.
    fn tags_changed(&mut self, cx: &mut Context<Self>) {
        self.grid.update(cx, |g, cx| g.refresh_tag_state(cx));
        self.props.update(cx, |p, cx| p.refresh_tags(cx));
    }

    /// The Tools menu of the toolbar.
    fn tools_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui_kit::component::button::Button;
        use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
        let me = cx.entity().downgrade();
        Button::new("tools").label("Tools").dropdown_menu(move |menu, window, cx| {
            let Some(root) = me.upgrade() else { return menu };
            let root = root.read(cx);
            let can_tag = !root.show_dedup && root.face_view.is_none()
                && root.props.read(cx).selected_image().is_some();
            let me = me.clone();
            let item = move |label: &'static str, f: fn(&mut Root, &mut Window, &mut Context<Root>)| {
                let me = me.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = me.update(cx, |r, cx| f(r, window, cx));
                })
            };
            let menu = menu.item(item("AI tag current folder", |r, _, cx| {
                if r.show_newfiles {
                    r.set_message("Open a folder first.".into(), cx);
                    return;
                }
                match r.grid.read(cx).source.clone() {
                    Some(Source::Folder(fid)) => r.ai.update(cx, |a, cx| a.tag_folder(fid, cx)),
                    _ => r.set_message("Open a folder first.".into(), cx),
                }
            }))
            .item(item("AI tag library", |r, _, cx| r.ai.update(cx, |a, cx| a.tag_library(cx))));
            let menu = if can_tag {
                menu.item(item("AI tag selected photo", |r, _, cx| {
                    if let Some(p) = r.props.read(cx).selected_image().cloned() {
                        r.ai.update(cx, |a, cx| a.tag_photo(p, cx));
                    }
                }))
            } else { menu };
            menu.separator()
            .item(item("Tag Manager…", |r, window, cx| {
                let me = cx.entity().downgrade();
                crate::tagmanager::open_tag_manager(
                    r.shared.clone(),
                    move |_, cx| {
                        let _ = me.update(cx, |r, cx| r.tags_changed(cx));
                    },
                    window,
                    cx,
                );
            }))
            .item(item("Find Duplicates…", |r, window, cx| r.open_dedup(window, cx)))
            .separator()
            .item(item("Import Stash metadata…", |r, window, cx| {
                r.stash.update(cx, |s, cx| s.import_local(window, cx));
            }))
            .item(item("Stash fingerprint statistics…", |r, window, cx| r.fingerprint_stats(window, cx)))
            .item(item("Generate Stash fingerprints for entire library…", |r, window, cx| {
                let stash = r.stash.downgrade();
                crate::sidebar_dialogs::confirm_dialog(window, cx, "Generate fingerprints for the entire library?",
                    "This processes all eligible videos in this profile. For a smaller job, right-click a folder or album instead.".into(),
                    "Generate", std::rc::Rc::new(move |_, cx| {
                        let _ = stash.update(cx, |s, cx| s.generate_fingerprints(vec![pichouse::db::FingerprintScope::Library], cx));
                    }));
            }))
            .item(item("Identify remaining videos in entire library via StashDB…", |r, window, cx| {
                r.stash.update(cx, |s, cx| s.backfill_remaining(vec![pichouse::db::FingerprintScope::Library], pichouse::db::LookupMode::Normal, window, cx));
            }))
            .item(item("Retry StashDB lookups in entire library…", |r, window, cx| {
                r.stash.update(cx, |s, cx| s.backfill_remaining(vec![pichouse::db::FingerprintScope::Library], pichouse::db::LookupMode::Retry, window, cx));
            }))
            .item(item("Review Stash Matches…", |r, window, cx| r.open_stash_review(window, cx)))
            .submenu("Check Media Files", window, cx, move |sub, _, _| {
                use pichouse::media_check::Mode;
                sub.item(item("Quick check", |r, _, cx| r.check_media(Mode::Quick, cx)))
                    .item(item("Full check", |r, _, cx| r.check_media(Mode::Full, cx)))
            })
        })
    }

    fn fingerprint_stats(&self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::button::Button;
        use gpui_kit::component::WindowExt;
        let lib = self.shared.lib.clone();
        let work = cx.background_executor().spawn(async move { lib.stash_fingerprint_stats() });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |r, window, cx| {
                let s = match result {
                    Ok(s) => s,
                    Err(e) => {
                        r.set_message(format!("Cannot count Stash fingerprints: {e}"), cx);
                        return;
                    }
                };
                window.open_dialog(cx, move |dialog, _, _| {
                    let mut body = div().flex().flex_col().gap_2();
                    for (label, count) in [
                        ("Videos in this profile (excluding missing files)", s.total),
                        ("With a fingerprint", s.cached),
                        ("Without a fingerprint", s.total - s.cached),
                        ("Awaiting a usable duration", s.no_duration),
                        ("With Stash metadata", s.matched),
                        ("With a fingerprint and no match", s.ready),
                    ] {
                        body = body.child(div().flex().justify_between().child(label).child(count.to_string()));
                    }
                    dialog.title("Stash fingerprint statistics").w(px(460.0)).child(body).footer(
                        div().flex().justify_end().child(Button::new("close-fingerprint-stats").label("Close")
                            .on_click(|_, window, cx| window.close_dialog(cx))),
                    )
                });
            });
        }).detach();
    }

    fn check_media(&mut self, mode: pichouse::media_check::Mode, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        if self.media_cancel.is_some() { return }
        let cancel = Arc::new(AtomicBool::new(false));
        self.media_cancel = Some(cancel.clone());
        self.media_progress = "Preparing the media check…".into();
        cx.notify();
        let lib = self.shared.lib.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let mut last = None::<std::time::Instant>;
            let result = pichouse::media_check::run(&lib, mode, &cancel, |done, total, name| {
                if tx.is_closed() { cancel.store(true, Ordering::Relaxed); return }
                if last.is_none_or(|at| at.elapsed().as_millis() >= 200) {
                    let name: String = name.chars().take(42).collect();
                    let _ = tx.force_send((false, format!("{mode:?} check: {done}/{total}   {name}")));
                    last = Some(std::time::Instant::now());
                }
            });
            let message = match result {
                Err(e) => format!("Media check stopped: {e}"),
                Ok(n) if cancel.load(Ordering::Relaxed) => format!("Media check cancelled. Checked {n} files."),
                Ok(n) => match lib.problem_counts() {
                    Ok(counts) => format!("Checked {n} files. Problem files in the library: {}.", counts[0]),
                    Err(e) => format!("Checked {n} files. Cannot count problems: {e}"),
                },
            };
            let _ = tx.force_send((true, message));
        });
        cx.spawn(async move |this, cx| {
            while let Ok((done, message)) = rx.recv().await {
                if this.update(cx, |r, cx| {
                    if done {
                        r.media_cancel = None;
                        r.media_progress.clear();
                        r.set_message(message, cx);
                    } else {
                        r.media_progress = message;
                        cx.notify();
                    }
                }).is_err() || done { return }
            }
            let _ = this.update(cx, |r, cx| {
                r.media_cancel = None;
                r.media_progress.clear();
                r.set_message("The media check stopped unexpectedly.".into(), cx);
            });
        }).detach();
    }

    fn immich_action(&mut self, a: ImmichAction, window: &mut Window, cx: &mut Context<Self>) {
        self.close_viewer(window, cx);
        self.immich.update(cx, |i, cx| match a {
            ImmichAction::Timeline(sid) => i.show_timeline(sid, "Timeline".into(), cx),
            ImmichAction::Album(sid, uuid, name) => i.show_album(sid, uuid, name, cx),
            ImmichAction::RefreshAlbums => i.refresh_albums(cx),
            ImmichAction::AlbumToLocal(sid, uuid, name) => i.open_album_to_local_dialog(sid, uuid, name, window, cx),
            ImmichAction::SyncDialog(fid, name) => i.open_sync_dialog(fid, name, window, cx),
            ImmichAction::SyncNow(fid) => {
                i.sync_folder_down(fid, cx);
                // Upload the local photos too, as the GTK UI does.
                let link = i.shared_lib().immich_folder_link(fid).ok().flatten();
                if let Some(link) = link {
                    i.upload_to(link.server_id, UploadSource::Folder(fid), UploadTarget::ExistingAlbum(link.immich_album_id), cx);
                }
            }
            ImmichAction::UploadFolder(fid, name) => i.open_upload_dialog(UploadSource::Folder(fid), name, window, cx),
            ImmichAction::UploadAlbum(aid, name) => i.open_upload_dialog(UploadSource::Album(aid), name, window, cx),
        });
    }

    /// Queue the thumbnails of all folders under a library root.
    fn enrich_root(&mut self, root: &str, cx: &mut Context<Self>) {
        let prefix = format!("{}{}", root.trim_end_matches('/'), std::path::MAIN_SEPARATOR);
        let ids: Vec<i64> = self
            .shared
            .lib
            .folders()
            .unwrap_or_default()
            .into_iter()
            .filter(|f| f.path == root || f.path.starts_with(&prefix))
            .map(|f| f.id)
            .collect();
        log::debug!("root: enrich {} folders under {root}", ids.len());
        self.bg.update(cx, |b, _| {
            for id in &ids {
                b.enqueue_folder(*id);
            }
        });
        self.set_message(format!("Generating thumbnails in {} folders…", ids.len()), cx);
    }

    fn open_dedup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = match self.grid.read(cx).source {
            Some(Source::Folder(fid)) => Some(fid),
            _ => None,
        };
        self.dedup.update(cx, |d, cx| d.open_dialog(folder, window, cx));
    }

    /// Review queue for probabilistic `stashdb_api` matches: Accept sets
    /// `confirmed = 1`, Reject deletes the row. A `stash_local` match is
    /// exact and never appears here. See issue #42 on the "Stash metadata
    /// backfill" Gitea milestone.
    fn open_stash_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::button::{Button, ButtonVariants};
        use gpui_kit::component::WindowExt;
        let lib = self.shared.lib.clone();
        let me = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let pending = lib.unconfirmed_stashdb_api_matches().unwrap_or_default();
            let mut body = div().id("stash-review-scroll").flex().flex_col().gap_2().py_2().max_h(px(420.0)).overflow_y_scroll();
            if pending.is_empty() {
                body = body.child(
                    div().text_color(rgb(0x888888)).child("No pending stashdb.org matches to review."),
                );
            }
            for p in &pending {
                let photo_id = p.photo.id;
                let m = &p.stash_match;
                let lib = lib.clone();
                let me = me.clone();
                let lib2 = lib.clone();
                let me2 = me.clone();
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(0x303036))
                        .child(
                            div().flex_1().flex().flex_col().child(p.photo.filename.clone()).child(
                                div().text_xs().text_color(rgb(0x888888)).child(format!(
                                    "{} · {} · distance {}",
                                    m.title.clone().unwrap_or_else(|| "—".into()),
                                    m.studio.clone().unwrap_or_else(|| "—".into()),
                                    m.distance.map(|d| d.to_string()).unwrap_or_else(|| "—".into()),
                                )),
                            ),
                        )
                        .child(Button::new(("stash-accept", photo_id as usize)).label("Accept").on_click(
                            move |_, window, cx| {
                                let _ = lib.confirm_stash_match(photo_id);
                                let _ = me.update(cx, |r, cx| {
                                    r.props.update(cx, |p, cx| p.refresh_stash_match(cx));
                                });
                                window.refresh();
                            },
                        ))
                        .child(Button::new(("stash-reject", photo_id as usize)).danger().label("Reject").on_click(
                            move |_, window, cx| {
                                if let Err(err) = lib2.reject_stash_match(photo_id) {
                                    let _ = me2.update(cx, |r, cx| {
                                        r.set_message(format!("Could not reject the Stash match: {err}"), cx);
                                    });
                                    return;
                                }
                                let _ = me2.update(cx, |r, cx| {
                                    r.grid.update(cx, |g, cx| g.refresh_stash_matches(cx));
                                    r.props.update(cx, |p, cx| p.refresh_stash_match(cx));
                                });
                                window.refresh();
                            },
                        )),
                );
            }
            dialog.title("Review Stash Matches").w(px(520.0)).child(body).footer(
                div().flex().flex_row().justify_end().child(
                    Button::new("close-stash-review")
                        .label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
        });
    }

    fn set_message(&mut self, m: String, cx: &mut Context<Self>) {
        self.message = m;
        cx.notify();
    }

    /// Faces changed in a scan or a regroup. Reload all views that show faces.
    fn faces_changed(&mut self, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, cx| s.reload(cx));
        self.grid.update(cx, |g, cx| g.reload(cx));
        self.faces.update(cx, |v, cx| v.refresh(cx));
        self.chars.update(cx, |v, cx| v.refresh(cx));
        cx.notify();
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use pichouse::model::MediaFilter::{All, Photos, Videos};
        let active = self.grid.read(cx).filter.media;
        let mut media = div().flex().flex_none().gap_1().items_center();
        for (mode, label) in [(All, "All"), (Photos, "Photos"), (Videos, "Videos")] {
            media = media.child(
                div().id(label).px_2().py_0p5().rounded_sm().text_xs().cursor_pointer()
                    .bg(if active == mode { rgb(0x2f4f7f) } else { rgb(0x2c2c33) })
                    .hover(|d| d.bg(rgb(0x3a3a44)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.grid.update(cx, |g, cx| g.set_media(mode, cx));
                    }))
                    .child(label),
            );
        }
        let mut sizes = div().flex().flex_row().gap_1().items_center();
        let all_sizes = self.shared.prefs().sizes.clone();
        for (i, s) in all_sizes.iter().enumerate() {
            let on = i == self.active;
            sizes = sizes.child(
                div()
                    .id(("size", i))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .cursor_pointer()
                    .bg(if on { rgb(0x2f4f7f) } else { rgb(0x2c2c33) })
                    .hover(|d| d.bg(rgb(0x3a3a44)))
                    .on_click(cx.listener(move |this, _, window, cx| this.set_size(i, window, cx)))
                    .child(s.to_string()),
            );
        }
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(0x303036))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("pichouse"))
            .when(self.back_to.is_some(), |d| {
                d.child(tool_button("back", "← Back", cx.listener(|this, _, window, cx| this.go_back(window, cx))))
            })
            .child(div().flex_1().min_w_0().truncate().text_color(rgb(0xaaaaaa)).child(self.title.clone()))
            .child(tool_button("refresh", "Refresh library", cx.listener(|this, _, _, cx| {
                this.bg.update(cx, |b, cx| b.reconcile(true, false, cx));
            })))
            .child(tool_button("fullcheck", "Full check", cx.listener(|this, _, _, cx| {
                this.bg.update(cx, |b, cx| b.reconcile(true, true, cx));
            })))
            .child(tool_button("genthumbs", "Generate thumbnails", cx.listener(|this, _, _, cx| {
                this.bg.update(cx, |b, _| b.generate_all());
            })))
            .child(tool_button("props", "Properties", cx.listener(|this, _, _, cx| {
                this.props_visible = !this.props_visible;
                let v = if this.props_visible { "1" } else { "0" };
                let _ = this.shared.lib.set_setting(pichouse::prefs::KEY_PROPS_VISIBLE, v);
                cx.notify();
            })))
            .child(tool_button("faces", if self.grid.read(cx).show_faces { "Hide faces" } else { "Show faces" }, cx.listener(|this, _, _, cx| {
                this.grid.update(cx, |g, cx| g.toggle_faces(cx));
                cx.notify();
            })))
            .child(tool_button("slideshow", "Slideshow", cx.listener(|this, _, window, cx| {
                this.play_slideshow(window, cx);
            })))
            .child(self.tools_menu(cx))
            .child(tool_button("settings", "Settings", cx.listener(|this, _, window, cx| {
                this.open_settings(window, cx);
            })))
            .child(div().text_xs().text_color(rgb(0x888888)).child("Size"))
            .child(sizes)
            .child(media)
            .child(div().w(px(210.0)).child(Input::new(&self.search).cleanable(true)))
    }

    fn status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scanning = self.face_scan.read(cx).is_running()
            || self.style_scan.read(cx).is_running()
            || self.ai.read(cx).is_running()
            || self.dedup.read(cx).is_running()
            || self.ptr.read(cx).is_running()
            || self.immich.read(cx).is_running();
        let g = self.grid.read(cx);
        let text = if self.show_newfiles {
            let (count, selected) = self.newfiles.read(cx).counts();
            format!("{count} files   {selected} selected")
        } else if g.is_loading() {
            "Loading…".to_string()
        } else if g.source.is_none() {
            String::new()
        } else {
            format!(
                "{} files   {} selected   query {} ms   {} thumbnails in memory",
                g.photo_count(),
                g.selected_count(),
                g.load_ms,
                g.cached_count()
            )
        };
        div()
            .flex()
            .flex_row()
            .px_3()
            .py_1()
            .text_xs()
            .text_color(rgb(0xaaaaaa))
            .border_t_1()
            .border_color(rgb(0x303036))
            .child(div().flex_1().child(text))
            .child(if self.media_cancel.is_some() { self.media_progress.clone() } else { self.message.clone() })
            .when_some(self.stash.read(cx).fingerprint_cancel(), |d, (cancel, label)| {
                d.child(div().id("cancel-stash-fingerprints").ml_2().px_2().rounded_sm().cursor_pointer()
                    .bg(rgb(0x2c2c33)).hover(|d| d.bg(rgb(0x3a3a44)))
                    .on_click(cx.listener(move |r, _, _, cx| {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        r.set_message("Cancelling the Stash job…".into(), cx);
                    })).child(label))
            })
            .when_some(self.media_cancel.clone(), |d, cancel| {
                d.child(div().id("cancel-media-check").ml_2().px_2().rounded_sm().cursor_pointer()
                    .bg(rgb(0x2c2c33)).hover(|d| d.bg(rgb(0x3a3a44)))
                    .on_click(cx.listener(move |r, _, _, cx| {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        r.media_progress = "Cancelling the media check…".into();
                        cx.notify();
                    })).child("Cancel media check"))
            })
            .when(scanning, |d| {
                d.child(
                    div()
                        .id("scan-cancel")
                        .ml_2()
                        .px_2()
                        .rounded_sm()
                        .bg(rgb(0x2c2c33))
                        .hover(|d| d.bg(rgb(0x3a3a44)))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.face_scan.update(cx, |s, _| s.cancel());
                            this.style_scan.update(cx, |s, _| s.cancel());
                            this.ai.update(cx, |s, _| s.cancel());
                            this.dedup.update(cx, |s, _| s.cancel());
                            this.ptr.update(cx, |s, _| s.cancel());
                            this.immich.update(cx, |s, _| s.cancel());
                            this.set_message("Cancelling…".into(), cx);
                        }))
                        .child("Cancel"),
                )
            })
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.viewer_open && self.viewer.read(cx).video_fullscreen() {
            return div().size_full().relative().child(self.viewer.clone()).into_any_element();
        }
        let slideshow = self.viewer.read(cx).is_slideshow();
        let props_w = if self.props_visible { PROPS_W } else { 0.0 };
        let available = f32::from(window.viewport_size().width) - props_w;
        let width = sidebar_width(self.sidebar_width, available);
        let grid_w = available - width - 20.0;
        self.grid.update(cx, |g, _| g.width = grid_w.max(100.0));
        self.newfiles.update(cx, |v, _| v.width = grid_w.max(100.0));
        self.dedup.update(cx, |v, _| v.width = grid_w.max(100.0));
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(0x1c1c1f))
            .text_color(rgb(0xdddddd))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                let k = &e.keystroke;
                if k.modifiers.control && k.key == "," {
                    this.open_settings(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .w(px(width - DIVIDER))
                            .flex_none()
                            .h_full()
                            .bg(rgb(0x202024))
                            .child(self.sidebar.clone()),
                    )
                    .child(div().id("sidebar-divider").flex_none().w(px(DIVIDER)).h_full()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .bg(rgb(if self.resize_offset.is_some() { 0x4a90e2 } else { 0x303036 }))
                        .hover(|d| d.bg(rgb(0x4a90e2)))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                            this.resize_offset = Some(width - f32::from(e.position.x));
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_resize))
                        .on_mouse_up_out(MouseButton::Left, cx.listener(Self::finish_resize)))
                    .child(div().flex_1().min_w_0().h_full().relative().map(|d| {
                        if self.viewer_open && !slideshow {
                            d.child(self.viewer.clone())
                        } else if self.show_dedup {
                            d.child(self.dedup.clone())
                        } else if self.face_view == Some(false) {
                            d.child(self.faces.clone())
                        } else if self.face_view == Some(true) {
                            d.child(self.chars.clone())
                        } else if self.show_newfiles {
                            d.child(self.newfiles.clone())
                        } else {
                            d.child(self.grid.clone())
                        }
                    }))
                    .when(self.props_visible, |d| {
                        d.child(
                            div()
                                .w(px(PROPS_W))
                                .flex_none()
                                .h_full()
                                .bg(rgb(0x202024))
                                .border_l_1()
                                .border_color(rgb(0x303036))
                                .child(self.props.clone()),
                        )
                    }),
            )
            .child(self.status(cx))
            .when(self.viewer_open && slideshow, |d| d.child(self.viewer.clone()))
            .when_some(self.resize_offset, |d, offset| d.child(
                div().absolute().inset_0().occlude().cursor(CursorStyle::ResizeLeftRight)
                    .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                        if e.pressed_button != Some(MouseButton::Left) {
                            this.resize_offset = None;
                        } else {
                            this.sidebar_width = sidebar_width(f32::from(e.position.x) + offset, available);
                        }
                        cx.notify();
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_resize))
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod sidebar_tests {
    use super::sidebar_width;

    #[test]
    fn saved_width_and_window_limits() {
        assert_eq!(sidebar_width(300., 1200.), 300.);
        assert_eq!(sidebar_width(32., 1200.), 160.);
        assert_eq!(sidebar_width(620., 700.), 500.);
        assert_eq!(sidebar_width(620., 1200.), 620.);
        assert_eq!(sidebar_width(300., 120.), 120.);
    }
}

fn tool_button(
    id: &'static str,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2()
        .py_0p5()
        .rounded_sm()
        .text_xs()
        .cursor_pointer()
        .bg(rgb(0x2c2c33))
        .hover(|d| d.bg(rgb(0x3a3a44)))
        .on_click(on_click)
        .child(label)
}
