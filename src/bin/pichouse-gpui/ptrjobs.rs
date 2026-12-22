//! The PTR tag database jobs: refresh and move. Also the lookup helpers.
//! A worker thread sends `Msg` values. A GPUI task reads them and emits
//! `PtrEvent` values.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gpui_kit::*;
use pichouse::db::Library;
use pichouse::model::TagSource;
use pichouse::prefs;
use pichouse::ptr;
use pichouse::ptr::place::{self, FsVerdict};

use crate::Shared;

const DEFAULT_EXCLUDE: &str = "filename, title, source, url, page, booru";

/// The PTR settings, read from the `settings` table.
#[derive(Clone, Debug)]
pub struct PtrSettings {
    pub enabled: bool,
    pub path: PathBuf,
    pub url: String,
    pub key: String,
    pub max_gb_per_day: f64,
    pub exclude: Vec<String>,
    pub add_parents: bool,
}

pub fn default_path() -> PathBuf {
    pichouse::db::shared_dir().unwrap_or_else(|_| PathBuf::from(".")).join("ptr.db")
}

pub fn load(lib: &Library) -> PtrSettings {
    let get = |k, d: &str| lib.get_setting(k, d).unwrap_or_else(|_| d.to_string());
    let path = get(prefs::KEY_PTR_PATH, "");
    PtrSettings {
        enabled: get(prefs::KEY_PTR_ENABLED, "0") == "1",
        path: if path.trim().is_empty() { default_path() } else { PathBuf::from(path) },
        url: get(prefs::KEY_PTR_URL, ptr::client::DEFAULT_BASE_URL),
        key: get(prefs::KEY_PTR_KEY, ""),
        max_gb_per_day: get(prefs::KEY_PTR_MAX_GB, "2").parse().unwrap_or(2.0),
        exclude: get(prefs::KEY_PTR_EXCLUDE_NS, DEFAULT_EXCLUDE)
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        add_parents: get(prefs::KEY_PTR_PARENTS, "0") == "1",
    }
}

/// True while a move runs. Lookups stop during a move.
static MOVING: AtomicBool = AtomicBool::new(false);

/// The PTR tags of each photo, normalized to the pichouse tag style. Returns
/// `None` when the feature is off, a move runs, or the database cannot open.
pub fn lookup(lib: &Library, ids: &[i64]) -> Option<HashMap<i64, Vec<String>>> {
    let s = load(lib);
    if !s.enabled || MOVING.load(Ordering::Relaxed) {
        return None;
    }
    let reader = ptr::lookup::PtrReader::open(&s.path).ok()?;
    let opts = ptr::lookup::LookupOptions { exclude_namespaces: s.exclude, add_parents: s.add_parents };
    let mut out = HashMap::new();
    for id in ids {
        let Ok(Some(p)) = lib.photo_by_id(*id) else { continue };
        let mut tags: Vec<String> = reader
            .tags_for_sha256(&p.hash, &opts)
            .unwrap_or_default()
            .iter()
            .map(|t| ptr::lookup::normalize(t))
            .collect();
        tags.sort();
        tags.dedup();
        out.insert(*id, tags);
    }
    Some(out)
}

/// The `ptr.db` path and the lookup options for a background lookup.
/// Returns `None` when the feature is off or a move runs. It does not open
/// the database.
#[allow(dead_code)]
pub fn lookup_params(lib: &Library) -> Option<(PathBuf, ptr::lookup::LookupOptions)> {
    let s = load(lib);
    if !s.enabled || MOVING.load(Ordering::Relaxed) {
        return None;
    }
    Some((s.path, ptr::lookup::LookupOptions { exclude_namespaces: s.exclude, add_parents: s.add_parents }))
}

/// True when PTR lookups are possible now.
pub fn available(lib: &Library) -> bool {
    let s = load(lib);
    s.enabled && !MOVING.load(Ordering::Relaxed) && ptr::lookup::PtrReader::open(&s.path).is_ok()
}

/// Add the PTR tags to the photos as user tags. Returns the number of
/// photos that got tags.
pub fn import(lib: &Library, ids: &[i64]) -> Result<usize, String> {
    let Some(map) = lookup(lib, ids) else {
        return Err("The PTR tag database is off or not available.".into());
    };
    let mut n = 0;
    for (id, tags) in map {
        if tags.is_empty() {
            continue;
        }
        lib.add_photo_tags(id, &tags, TagSource::User).map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

pub enum PtrEvent {
    /// Progress or result text.
    Status(String),
    /// The job finished (also on error or cancel).
    Done,
}

enum Msg {
    Status(String),
    Finished,
}

pub struct PtrJobs {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    cancel: Arc<AtomicBool>,
    running: bool,
    _reader: Task<()>,
}

impl EventEmitter<PtrEvent> for PtrJobs {}

impl PtrJobs {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        PtrJobs { shared, tx, cancel: Arc::new(AtomicBool::new(false)), running: false, _reader: reader }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Status(t) => cx.emit(PtrEvent::Status(t)),
            Msg::Finished => {
                self.running = false;
                cx.emit(PtrEvent::Done);
            }
        }
    }

    /// Start a job. Returns the cancel flag, or None when a job runs.
    fn begin(&mut self, cx: &mut Context<Self>) -> Option<Arc<AtomicBool>> {
        if self.running {
            cx.emit(PtrEvent::Status("A PTR job runs. Wait for it or cancel it first.".into()));
            return None;
        }
        self.running = true;
        self.cancel = Arc::new(AtomicBool::new(false));
        Some(self.cancel.clone())
    }

    /// Download and apply the new PTR updates in the background.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let s = load(&self.shared.lib);
        if s.key.trim().is_empty() {
            cx.emit(PtrEvent::Status("PTR: enter the access key first.".into()));
            return;
        }
        if !s.path.exists() {
            cx.emit(PtrEvent::Status(
                "PTR: no database at this location. Run ptr-sync for the first sync.".into(),
            ));
            return;
        }
        let Some(cancel) = self.begin(cx) else { return };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = (|| -> Result<String, String> {
                let mut db = ptr::db::PtrDb::open(&s.path).map_err(|e| e.to_string())?;
                let client = ptr::client::Client::new(&s.url, &s.key)?;
                let limit = (s.max_gb_per_day > 0.0).then(|| (s.max_gb_per_day * 1e9) as u64);
                let n = ptr::sync::sync(client, &mut db, &cancel, None, limit, |p| {
                    let _ = tx.send_blocking(Msg::Status(format!("PTR: applied index {} of {}", p.index, p.last_index)));
                })?;
                if cancel.load(Ordering::Relaxed) {
                    return Ok(format!("PTR: cancelled after {n} indexes."));
                }
                db.build_lookup_indexes().map_err(|e| e.to_string())?;
                db.checkpoint().map_err(|e| e.to_string())?;
                Ok(format!("PTR: up to date. Applied {n} new indexes."))
            })();
            let text = r.unwrap_or_else(|e| format!("PTR error: {e}"));
            let _ = tx.send_blocking(Msg::Status(text));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Move the PTR database to `dir`. The file name stays `ptr.db`.
    pub fn move_to(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let new = dir.join("ptr.db");
        let old = load(&self.shared.lib).path;
        if new == old {
            return;
        }
        if let Some((ty, _)) = place::fs_info(&dir) {
            match place::check_fs(&ty) {
                FsVerdict::Refuse(m) => {
                    cx.emit(PtrEvent::Status(format!("PTR: cannot use this location. {m}")));
                    return;
                }
                FsVerdict::Warn(m) => cx.emit(PtrEvent::Status(format!("PTR: {m}"))),
                FsVerdict::Ok => {}
            }
        }
        let lib = self.shared.lib.clone();
        let store = move |p: &std::path::Path| {
            let v = if p == default_path() { String::new() } else { p.to_string_lossy().into_owned() };
            let _ = lib.set_setting(prefs::KEY_PTR_PATH, &v);
        };
        if !old.exists() {
            store(&new);
            cx.emit(PtrEvent::Status(format!("PTR: location set to {}.", new.display())));
            cx.emit(PtrEvent::Done);
            return;
        }
        if new.exists() {
            cx.emit(PtrEvent::Status(format!(
                "PTR: {} exists already. Delete it or select a different folder.",
                new.display()
            )));
            return;
        }
        let Some(cancel) = self.begin(cx) else { return };
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            MOVING.store(true, Ordering::Relaxed);
            let mut last = std::time::Instant::now();
            let r = place::move_db(&old, &new, &cancel, |d, t| {
                if last.elapsed().as_millis() > 200 {
                    last = std::time::Instant::now();
                    let _ = tx.send_blocking(Msg::Status(format!(
                        "PTR: moving {:.1} of {:.1} GB",
                        d as f64 / 1e9,
                        t as f64 / 1e9
                    )));
                }
            });
            MOVING.store(false, Ordering::Relaxed);
            let text = match r {
                Ok(()) => {
                    store(&new);
                    "PTR: the database moved.".to_string()
                }
                Err(e) => format!("PTR error: {e}"),
            };
            let _ = tx.send_blocking(Msg::Status(text));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }
}
