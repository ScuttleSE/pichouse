//! Immich jobs: upload, folder sync, album to local folder, album list
//! refresh, and album or timeline loads. All HTTP runs on worker threads.
//! A task on the GPUI main thread reads the channel and emits `ImmichEvent`
//! values. One long job (upload or sync) runs at a time.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::immich::Client;
use pichouse::model::{ImmichAlbum, ImmichServer, Photo};
use pichouse::prefs;

use crate::Shared;

/// How often to refresh the album list and pull remote assets down.
const REFRESH_INTERVAL: Duration = Duration::from_secs(300);

/// Where an album upload should land on the server.
pub enum UploadTarget {
    /// Create a new album with this name.
    NewAlbum(String),
    /// Add to an existing album with this Immich album id.
    ExistingAlbum(String),
}

/// The local source of photos to upload.
#[derive(Clone, Copy)]
pub enum UploadSource {
    /// A pichouse album: the union of its member folders' photos.
    Album(i64),
    /// A single scanned folder: the photos in that directory.
    Folder(i64),
}

pub enum ImmichEvent {
    Status(String),
    /// Local photos or folders changed (sync down, album to local): reload sidebar and grid.
    LibraryChanged,
    /// The cached album list changed: reload the sidebar.
    AlbumsChanged,
    /// Assets of an album or the timeline are loaded. The lead shows them in the grid.
    Assets { title: String, photos: Vec<Photo> },
    Done,
}

enum Msg {
    Event(ImmichEvent),
    Albums(i64, Vec<ImmichAlbum>),
    Finished,
}

pub struct Immich {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    cancel: Arc<AtomicBool>,
    running: bool,
    albums: HashMap<i64, Vec<ImmichAlbum>>,
    pending_auto: Vec<i64>,
    _reader: Task<()>,
    _periodic: Task<()>,
}

impl EventEmitter<ImmichEvent> for Immich {}

/// The pseudo path of an Immich asset.
pub fn immich_path(server_id: i64, asset_id: &str) -> String {
    format!("immich://{server_id}/{asset_id}")
}

/// Parse an `immich://<server_id>/<asset_id>` path into its parts.
pub fn parse_immich_path(path: &str) -> Option<(i64, String)> {
    let rest = path.strip_prefix("immich://")?;
    let (sid, asset) = rest.split_once('/')?;
    let server_id: i64 = sid.parse().ok()?;
    if asset.is_empty() {
        return None;
    }
    Some((server_id, asset.to_string()))
}

impl Immich {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        let periodic = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(REFRESH_INTERVAL).await;
            if this
                .update(cx, |this, cx| {
                    this.refresh_albums(cx);
                    this.sync_all_down_inner(true, cx);
                })
                .is_err()
            {
                break;
            }
        });
        Immich {
            shared,
            tx,
            cancel: Arc::new(AtomicBool::new(false)),
            running: false,
            albums: HashMap::new(),
            pending_auto: Vec::new(),
            _reader: reader,
            _periodic: periodic,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// The cached album list per server id.
    pub fn shared_lib(&self) -> Arc<pichouse::db::Library> {
        self.shared.lib.clone()
    }

    pub fn albums(&self) -> &HashMap<i64, Vec<ImmichAlbum>> {
        &self.albums
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Event(ev) => cx.emit(ev),
            Msg::Albums(server_id, albums) => {
                self.albums.insert(server_id, albums);
                cx.emit(ImmichEvent::AlbumsChanged);
            }
            Msg::Finished => {
                self.running = false;
                cx.emit(ImmichEvent::Done);
                if !self.pending_auto.is_empty() {
                    let ids = std::mem::take(&mut self.pending_auto);
                    self.autoupload_added(ids, cx);
                }
            }
        }
    }

    /// Start a long job. Returns the cancel flag, or None when a job runs.
    fn begin(&mut self, quiet: bool, cx: &mut Context<Self>) -> Option<Arc<AtomicBool>> {
        if self.running {
            if !quiet {
                cx.emit(ImmichEvent::Status("An Immich job is already running.".into()));
            }
            return None;
        }
        self.running = true;
        self.cancel = Arc::new(AtomicBool::new(false));
        Some(self.cancel.clone())
    }

    fn page_size(&self) -> i32 {
        self.shared
            .lib
            .get_setting(prefs::KEY_IMMICH_PAGE_SIZE, &prefs::DEFAULT_IMMICH_PAGE_SIZE.to_string())
            .ok()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(prefs::DEFAULT_IMMICH_PAGE_SIZE)
    }

    /// Refresh the album list for every server in the background.
    pub fn refresh_albums(&mut self, cx: &mut Context<Self>) {
        let servers = self.shared.lib.immich_servers().unwrap_or_default();
        if servers.is_empty() {
            self.albums.clear();
            cx.emit(ImmichEvent::AlbumsChanged);
            return;
        }
        for s in servers {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let client = Client::new(&s.base_url, &s.api_key);
                let albums = client.albums().unwrap_or_default();
                let _ = tx.send_blocking(Msg::Albums(s.id, albums));
            });
        }
    }

    pub fn show_album(&mut self, server_id: i64, album_id: String, name: String, cx: &mut Context<Self>) {
        let Ok(Some(server)) = self.shared.lib.immich_server(server_id) else { return };
        cx.emit(ImmichEvent::Status(format!("{name} — loading from Immich…")));
        let page_size = self.page_size();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let client = Client::new(&server.base_url, &server.api_key);
            let assets = client.album_assets(&album_id, page_size).unwrap_or_default();
            send_assets(&tx, server_id, name, assets);
        });
    }

    pub fn show_timeline(&mut self, server_id: i64, name: String, cx: &mut Context<Self>) {
        let Ok(Some(server)) = self.shared.lib.immich_server(server_id) else { return };
        cx.emit(ImmichEvent::Status(format!("{name} — loading from Immich…")));
        let page_size = self.page_size();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let client = Client::new(&server.base_url, &server.api_key);
            let assets = client.timeline_assets(page_size).unwrap_or_default();
            send_assets(&tx, server_id, name, assets);
        });
    }

    /// Test a server connection. Emits Status with the result.
    pub fn test_connection(&mut self, base_url: String, api_key: String, cx: &mut Context<Self>) {
        if base_url.trim().is_empty() {
            cx.emit(ImmichEvent::Status("Enter a URL first.".into()));
            return;
        }
        cx.emit(ImmichEvent::Status("Checking…".into()));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let client = Client::new(&base_url, &api_key);
            let msg = match client.test() {
                Ok(true) => "Server OK. API key accepted.".to_string(),
                Ok(false) => "Could not reach the server, or the API key is wrong.".to_string(),
                Err(e) => format!("Error: {e}"),
            };
            let _ = tx.send_blocking(Msg::Event(ImmichEvent::Status(msg)));
        });
    }

    // ---- upload ----

    pub fn upload_to(&mut self, server_id: i64, source: UploadSource, target: UploadTarget, cx: &mut Context<Self>) {
        let Ok(Some(server)) = self.shared.lib.immich_server(server_id) else { return };
        let Some(cancel) = self.begin(false, cx) else { return };
        cx.emit(ImmichEvent::Status("Uploading to Immich…".into()));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let photos = source_photos(&lib, source);
            upload_job(&tx, &cancel, &server, photos, target, false);
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Auto-upload newly added photos that live in a linked folder.
    pub fn autoupload_added(&mut self, added: Vec<i64>, cx: &mut Context<Self>) {
        if added.is_empty() {
            return;
        }
        if self.running {
            self.pending_auto.extend(added);
            return;
        }
        let lib = self.shared.lib.clone();
        let linked = lib.linked_immich_folders().unwrap_or_default();
        if linked.is_empty() {
            return;
        }
        let Some(cancel) = self.begin(true, cx) else { return };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let mut by_folder: HashMap<i64, Vec<Photo>> = HashMap::new();
            for id in added {
                if let Ok(Some(p)) = lib.photo_by_id(id) {
                    if linked.contains(&p.folder_id) {
                        by_folder.entry(p.folder_id).or_default().push(p);
                    }
                }
            }
            for (folder_id, photos) in by_folder {
                let Ok(Some(link)) = lib.immich_folder_link(folder_id) else { continue };
                let Ok(Some(server)) = lib.immich_server(link.server_id) else { continue };
                upload_job(&tx, &cancel, &server, photos, UploadTarget::ExistingAlbum(link.immich_album_id), true);
            }
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    // ---- sync ----

    /// Download Immich-only assets of one linked folder.
    pub fn sync_folder_down(&mut self, folder_id: i64, cx: &mut Context<Self>) {
        let Some(cancel) = self.begin(false, cx) else { return };
        let lib = self.shared.lib.clone();
        let page_size = self.page_size();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            sync_down(&lib, &tx, &cancel, folder_id, page_size);
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Download Immich-only assets of every linked folder.
    pub fn sync_all_down(&mut self, cx: &mut Context<Self>) {
        self.sync_all_down_inner(false, cx);
    }

    fn sync_all_down_inner(&mut self, quiet: bool, cx: &mut Context<Self>) {
        let linked = self.shared.lib.linked_immich_folders().unwrap_or_default();
        if linked.is_empty() {
            return;
        }
        let Some(cancel) = self.begin(quiet, cx) else { return };
        let lib = self.shared.lib.clone();
        let page_size = self.page_size();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for folder_id in linked {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                sync_down(&lib, &tx, &cancel, folder_id, page_size);
            }
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Link a folder to an album, pull down, then push local photos up.
    fn link_and_sync(&mut self, folder_id: i64, server: ImmichServer, target: UploadTarget, cx: &mut Context<Self>) {
        let Some(cancel) = self.begin(false, cx) else { return };
        let lib = self.shared.lib.clone();
        let page_size = self.page_size();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let album_id = match target {
                UploadTarget::ExistingAlbum(id) => id,
                UploadTarget::NewAlbum(name) => {
                    let client = Client::new(&server.base_url, &server.api_key);
                    match client.create_album(&name, &[]) {
                        Ok(id) => id,
                        Err(_) => {
                            send(&tx, ImmichEvent::Status("Immich: could not create the album.".into()));
                            let _ = tx.send_blocking(Msg::Finished);
                            return;
                        }
                    }
                }
            };
            if let Err(e) = lib.set_immich_folder_link(folder_id, server.id, &album_id) {
                send(&tx, ImmichEvent::Status(format!("Immich link failed: {e}")));
                let _ = tx.send_blocking(Msg::Finished);
                return;
            }
            send(&tx, ImmichEvent::LibraryChanged);
            sync_down(&lib, &tx, &cancel, folder_id, page_size);
            let photos = lib.photos_in_folder(folder_id).unwrap_or_default();
            upload_job(&tx, &cancel, &server, photos, UploadTarget::ExistingAlbum(album_id), false);
            let client = Client::new(&server.base_url, &server.api_key);
            if let Ok(albums) = client.albums() {
                let _ = tx.send_blocking(Msg::Albums(server.id, albums));
            }
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Create the local folder, link it to the album, and pull the album down.
    fn album_to_local(&mut self, server_id: i64, album_id: String, root: String, sub: String, cx: &mut Context<Self>) {
        let dir = std::path::Path::new(&root).join(&sub);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            cx.emit(ImmichEvent::Status(format!("Could not create folder: {e}")));
            return;
        }
        let folder = pichouse::model::Folder {
            path: dir.to_string_lossy().into_owned(),
            name: sub,
            mtime: 0,
            year: 0,
            ..Default::default()
        };
        let folder_id = match self.shared.lib.upsert_folder(&folder) {
            Ok(id) => id,
            Err(e) => {
                cx.emit(ImmichEvent::Status(format!("Could not add the folder: {e}")));
                return;
            }
        };
        if let Err(e) = self.shared.lib.set_immich_folder_link(folder_id, server_id, &album_id) {
            cx.emit(ImmichEvent::Status(format!("Immich link failed: {e}")));
            return;
        }
        cx.emit(ImmichEvent::LibraryChanged);
        self.sync_folder_down(folder_id, cx);
    }

    // ---- dialogs ----

    pub fn open_upload_dialog(
        &mut self,
        source: UploadSource,
        source_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let servers = self.shared.lib.immich_servers().unwrap_or_default();
        if servers.is_empty() {
            cx.emit(ImmichEvent::Status("Add an Immich server first (Settings → Immich).".into()));
            return;
        }
        let this = cx.weak_entity();
        let on_ok: Rc<dyn Fn(i64, UploadTarget, &mut App)> = Rc::new(move |server_id, target, cx| {
            if let Some(t) = this.upgrade() {
                t.update(cx, |t, cx| t.upload_to(server_id, source, target, cx));
            }
        });
        target_dialog(
            TargetDialog {
                title: "Upload to Immich",
                ok_label: "Upload",
                desc: format!("Upload \"{source_name}\" to Immich."),
                existing_label: "Add to existing album",
                default_name: source_name,
                servers,
                albums: self.albums.clone(),
            },
            on_ok,
            window,
            cx,
        );
    }

    pub fn open_sync_dialog(&mut self, folder_id: i64, folder_name: String, window: &mut Window, cx: &mut Context<Self>) {
        let servers = self.shared.lib.immich_servers().unwrap_or_default();
        if servers.is_empty() {
            cx.emit(ImmichEvent::Status("Add an Immich server first (Settings → Immich).".into()));
            return;
        }
        let this = cx.weak_entity();
        let lib = self.shared.lib.clone();
        let on_ok: Rc<dyn Fn(i64, UploadTarget, &mut App)> = Rc::new(move |server_id, target, cx| {
            let Ok(Some(server)) = lib.immich_server(server_id) else { return };
            if let Some(t) = this.upgrade() {
                t.update(cx, |t, cx| t.link_and_sync(folder_id, server, target, cx));
            }
        });
        target_dialog(
            TargetDialog {
                title: "Sync with Immich",
                ok_label: "Sync",
                desc: format!(
                    "Keep folder \"{folder_name}\" synced with an Immich album. New local photos upload, and new Immich photos download into this folder."
                ),
                existing_label: "Use existing album",
                default_name: folder_name,
                servers,
                albums: self.albums.clone(),
            },
            on_ok,
            window,
            cx,
        );
    }

    pub fn open_album_to_local_dialog(
        &mut self,
        server_id: i64,
        album_id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roots = self.shared.lib.library_folders().unwrap_or_default();
        if roots.is_empty() {
            cx.emit(ImmichEvent::Status("Add a library folder first (Settings → Library Folders).".into()));
            return;
        }
        let paths: Vec<String> = roots.into_iter().map(|r| r.path).collect();
        let input = cx.new(|cx| InputState::new(window, cx));
        let initial = sanitize_folder_name(&name);
        input.update(cx, |i, cx| i.set_value(initial, window, cx));
        let selected = Rc::new(RefCell::new(0usize));
        let this = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let mut roots_col = div().flex().flex_col().gap_1();
            for (i, p) in paths.iter().enumerate() {
                let sel = *selected.borrow() == i;
                let selected = selected.clone();
                roots_col = roots_col.child(
                    choice_row(format!("root-{i}"), p.clone(), sel).on_click(move |_, window, _| {
                        *selected.borrow_mut() = i;
                        window.refresh();
                    }),
                );
            }
            let ok = {
                let input = input.clone();
                let paths = paths.clone();
                let selected = selected.clone();
                let this = this.clone();
                let album_id = album_id.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let sub = sanitize_folder_name(input.read(cx).value().as_ref());
                    let Some(root) = paths.get(*selected.borrow()).cloned() else { return };
                    if sub.is_empty() {
                        return;
                    }
                    if let Some(t) = this.upgrade() {
                        let album_id = album_id.clone();
                        t.update(cx, |t, cx| t.album_to_local(server_id, album_id, root, sub, cx));
                    }
                    window.close_dialog(cx);
                }
            };
            dialog
                .title("Sync Immich album to local")
                .w(px(460.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .py_2()
                        .child(format!(
                            "Download Immich album \"{name}\" into a local folder and keep it synced both ways."
                        ))
                        .child("Library root")
                        .child(roots_col)
                        .child("Subfolder")
                        .child(Input::new(&input)),
                )
                .footer(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("ok").primary().label("Sync").on_click(ok)),
                )
        });
    }
}

// ---- dialog helpers ----

struct TargetDialog {
    title: &'static str,
    ok_label: &'static str,
    desc: String,
    existing_label: &'static str,
    default_name: String,
    servers: Vec<ImmichServer>,
    albums: HashMap<i64, Vec<ImmichAlbum>>,
}

struct TargetState {
    server: usize,
    new_mode: bool,
    album: Option<usize>,
}

fn choice_row(id: String, label: String, selected: bool) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .px_2()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .text_color(rgb(0xdddddd))
        .bg(if selected { rgb(0x2f4f7f) } else { rgb(0x202024) })
        .hover(|s| s.bg(rgb(0x2c2c33)))
        .child(label)
}

fn sorted_albums(d: &TargetDialog, server: usize) -> Vec<ImmichAlbum> {
    let mut v = d
        .servers
        .get(server)
        .and_then(|s| d.albums.get(&s.id))
        .cloned()
        .unwrap_or_default();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// A dialog that picks a server and a new or existing album.
fn target_dialog(
    d: TargetDialog,
    on_ok: Rc<dyn Fn(i64, UploadTarget, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| InputState::new(window, cx));
    let initial = d.default_name.clone();
    input.update(cx, |i, cx| i.set_value(initial, window, cx));
    let st = Rc::new(RefCell::new(TargetState { server: 0, new_mode: true, album: None }));
    let d = Rc::new(d);
    window.open_dialog(cx, move |dialog, _, _| {
        let (server, new_mode, album) = {
            let s = st.borrow();
            (s.server, s.new_mode, s.album)
        };
        let mut servers_col = div().flex().flex_col().gap_1();
        if d.servers.len() > 1 {
            servers_col = servers_col.child("Server");
            for (i, s) in d.servers.iter().enumerate() {
                let st = st.clone();
                servers_col = servers_col.child(choice_row(format!("srv-{i}"), s.name.clone(), i == server).on_click(
                    move |_, window, _| {
                        let mut g = st.borrow_mut();
                        g.server = i;
                        g.album = None;
                        window.refresh();
                    },
                ));
            }
        }
        let mode_row = |id: &str, label: &str, on: bool, value: bool| {
            let st = st.clone();
            choice_row(id.to_string(), label.to_string(), on).on_click(move |_, window, _| {
                st.borrow_mut().new_mode = value;
                window.refresh();
            })
        };
        let mut albums_col = div()
            .id("albums")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(200.0))
            .overflow_y_scroll();
        if !new_mode {
            for (i, a) in sorted_albums(&d, server).into_iter().enumerate() {
                let st = st.clone();
                albums_col = albums_col.child(choice_row(format!("alb-{i}"), a.name, album == Some(i)).on_click(
                    move |_, window, _| {
                        st.borrow_mut().album = Some(i);
                        window.refresh();
                    },
                ));
            }
        }
        let ok = {
            let st = st.clone();
            let d = d.clone();
            let input = input.clone();
            let on_ok = on_ok.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let (server, new_mode, album) = {
                    let s = st.borrow();
                    (s.server, s.new_mode, s.album)
                };
                let Some(srv) = d.servers.get(server) else { return };
                let target = if new_mode {
                    let name = input.read(cx).value().trim().to_string();
                    if name.is_empty() {
                        return;
                    }
                    UploadTarget::NewAlbum(name)
                } else {
                    let Some(a) = album.and_then(|i| sorted_albums(&d, server).into_iter().nth(i)) else {
                        return;
                    };
                    UploadTarget::ExistingAlbum(a.id)
                };
                on_ok(srv.id, target, cx);
                window.close_dialog(cx);
            }
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .child(d.desc.clone())
            .child(servers_col)
            .child(mode_row("mode-new", "Create new album", new_mode, true));
        if new_mode {
            body = body.child(Input::new(&input));
        }
        body = body.child(mode_row("mode-existing", d.existing_label, !new_mode, false));
        if !new_mode {
            body = body.child(albums_col);
        }
        dialog
            .title(d.title)
            .w(px(460.0))
            .child(body)
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("ok").primary().label(d.ok_label).on_click(ok)),
            )
    });
}

// ---- worker helpers ----

fn send(tx: &async_channel::Sender<Msg>, ev: ImmichEvent) {
    let _ = tx.send_blocking(Msg::Event(ev));
}

fn send_assets(tx: &async_channel::Sender<Msg>, server_id: i64, title: String, assets: Vec<pichouse::model::ImmichAsset>) {
    let photos: Vec<Photo> = assets
        .iter()
        .map(|a| Photo {
            path: immich_path(server_id, &a.id),
            filename: a.filename.clone(),
            width: a.width,
            height: a.height,
            taken_at: a.taken_at,
            ..Default::default()
        })
        .collect();
    send(tx, ImmichEvent::Status(format!("{title} — {} photos (Immich)", photos.len())));
    send(tx, ImmichEvent::Assets { title, photos });
}

fn source_photos(lib: &pichouse::db::Library, source: UploadSource) -> Vec<Photo> {
    match source {
        UploadSource::Album(id) => lib.photos_in_album(id).unwrap_or_default(),
        UploadSource::Folder(id) => lib.photos_in_folder(id).unwrap_or_default(),
    }
}

/// Upload photos, then put the assets in the target album. Runs on a worker
/// thread. `auto` makes the messages brief and skips new album creation.
fn upload_job(
    tx: &async_channel::Sender<Msg>,
    cancel: &AtomicBool,
    server: &ImmichServer,
    photos: Vec<Photo>,
    target: UploadTarget,
    auto: bool,
) {
    let total = photos.len();
    if total == 0 {
        if !auto {
            send(tx, ImmichEvent::Status("No photos to upload.".into()));
        }
        return;
    }
    let client = Client::new(&server.base_url, &server.api_key);
    let mut asset_ids: Vec<String> = Vec::new();
    let (mut uploaded, mut duplicate, mut failed) = (0usize, 0usize, 0usize);
    let label = if auto { "Auto-uploading to Immich…" } else { "Uploading to Immich…" };
    for (i, p) in photos.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let created = if p.taken_at > 0 { p.taken_at } else { p.mod_time };
        match client.upload_asset(std::path::Path::new(&p.path), &p.filename, created, p.mod_time) {
            Ok(o) => {
                if o.duplicate {
                    duplicate += 1;
                } else {
                    uploaded += 1;
                }
                asset_ids.push(o.asset_id);
            }
            Err(_) => failed += 1,
        }
        send(tx, ImmichEvent::Status(format!("{label} {}/{total}", i + 1)));
    }
    let summary = format!("Immich upload done: {uploaded} new, {duplicate} already present, {failed} failed.");
    if cancel.load(Ordering::Relaxed) {
        send(tx, ImmichEvent::Status(summary));
        return;
    }
    let res = match target {
        UploadTarget::NewAlbum(name) => client.create_album(&name, &asset_ids).map(|_| ()),
        UploadTarget::ExistingAlbum(id) => client.add_assets_to_album(&id, &asset_ids),
    };
    match res {
        Ok(()) => {
            send(tx, ImmichEvent::Status(summary));
            if let Ok(albums) = client.albums() {
                let _ = tx.send_blocking(Msg::Albums(server.id, albums));
            }
        }
        Err(e) => send(tx, ImmichEvent::Status(format!("Immich upload error: album step failed: {e}"))),
    }
}

/// Download the assets of a linked folder's album that the folder lacks.
/// Match by file name, so a file never downloads or uploads twice.
fn sync_down(
    lib: &pichouse::db::Library,
    tx: &async_channel::Sender<Msg>,
    cancel: &AtomicBool,
    folder_id: i64,
    page_size: i32,
) {
    let Ok(Some(link)) = lib.immich_folder_link(folder_id) else { return };
    let Ok(Some(server)) = lib.immich_server(link.server_id) else { return };
    let Ok(Some(folder)) = lib.folder_by_id(folder_id) else { return };
    let local: std::collections::HashSet<String> = lib
        .photos_in_folder(folder_id)
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.filename.to_lowercase())
        .collect();
    let client = Client::new(&server.base_url, &server.api_key);
    let assets = client.album_assets(&link.immich_album_id, page_size).unwrap_or_default();
    let mut downloaded = 0usize;
    let mut failed = 0usize;
    let mut unsupported = false;
    for a in assets {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if a.filename.is_empty() || local.contains(&a.filename.to_lowercase()) {
            continue;
        }
        let dest = unique_dest(&folder.path, &a.filename);
        let bytes = match client.asset_original(&a.id) {
            Ok(bytes) if !bytes.is_empty() => bytes,
            _ => {
                failed += 1;
                continue;
            }
        };
        match pichouse::immich::publish_new_file(&dest, |f| f.write_all(&bytes)) {
            Ok(()) => {
                downloaded += 1;
                send(tx, ImmichEvent::Status(format!("Downloading from Immich… {downloaded}")));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => {
                send(tx, ImmichEvent::Status(format!("Immich download stopped: {e}")));
                unsupported = true;
                break;
            }
            Err(e) => {
                log::warn!("Immich download of {} failed: {e}", a.filename);
                failed += 1;
            }
        }
    }
    if downloaded > 0 {
        pichouse::reconcile::reconcile_one_dir(lib, std::path::Path::new(&folder.path));
        send(tx, ImmichEvent::Status(format!("Downloaded {downloaded} photo(s) from Immich.")));
        send(tx, ImmichEvent::LibraryChanged);
    }
    if failed > 0 && !unsupported {
        send(tx, ImmichEvent::Status(format!("{failed} photo(s) from Immich failed. Sync again to retry.")));
    }
}

/// Choose a path in `dir` for `filename`. Add a number if the name is taken.
fn unique_dest(dir: &str, filename: &str) -> std::path::PathBuf {
    let base = std::path::Path::new(dir).join(filename);
    if !base.exists() {
        return base;
    }
    let stem = std::path::Path::new(filename)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| filename.to_string());
    let ext = std::path::Path::new(filename)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..10000 {
        let cand = std::path::Path::new(dir).join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    base
}

/// Make a filesystem-safe folder name from an album name.
fn sanitize_folder_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    cleaned.trim().to_string()
}
