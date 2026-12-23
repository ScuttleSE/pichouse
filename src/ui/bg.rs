//! Background work: Phase 2 enrichment and the library reconcile. Worker
//! threads send `Msg` values through a channel. A task on the GPUI main
//! thread reads the channel and emits `BgEvent` values.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::*;
use pichouse::db::Library;
use pichouse::model::PhotoScanState;
use pichouse::reconcile::{self, Report};
use pichouse::scan;
use pichouse::thumb::Generator;

use crate::Shared;

const ENRICH_WORKERS: usize = 2;
const REFRESH_EVERY: usize = 12;
const NICE_SLEEP_MS: u64 = 40;
const PERIODIC: Duration = Duration::from_secs(15 * 60);

enum Msg {
    VideosChanged,
    Progress { done: usize, total: usize },
    FolderDone(i64),
    EnrichFinished,
    Reconciled(Report, Arc<AtomicBool>),
}

pub enum BgEvent {
    /// Photo data changed. Reload the grid.
    PhotosChanged,
    /// Folders or counts changed. Reload the sidebar and the grid.
    LibraryChanged,
    Status(String),
}

pub struct Background {
    videos: std::sync::mpsc::SyncSender<()>,
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    queue: Arc<Mutex<VecDeque<i64>>>,
    enrich_cancel: Option<Arc<AtomicBool>>,
    nice: Arc<AtomicBool>,
    reconcile_cancel: Option<Arc<AtomicBool>>,
    last_reconcile: Option<Instant>,
    since_refresh: usize,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<BgEvent> for Background {}

impl Background {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        let timer = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(60)).await;
            let ok = this.update(cx, |this, cx| {
                let due = this.last_reconcile.map_or(true, |t| t.elapsed() >= PERIODIC);
                if due && this.reconcile_cancel.is_none() {
                    this.reconcile(false, false, cx);
                }
            });
            if ok.is_err() {
                break;
            }
        });
        let (videos, work) = std::sync::mpsc::sync_channel(1);
        let lib = shared.lib.clone();
        let events = tx.clone();
        std::thread::spawn(move || {
            while work.recv().is_ok() {
                match lib.probe_videos() {
                    Ok(0) => (),
                    Ok(_) => { let _ = events.send_blocking(Msg::VideosChanged); }
                    Err(e) => log::warn!("Video metadata: {e}"),
                }
            }
        });
        Background {
            videos,
            shared,
            tx,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            enrich_cancel: None,
            nice: Arc::new(AtomicBool::new(false)),
            reconcile_cancel: None,
            last_reconcile: None,
            since_refresh: 0,
            _tasks: vec![reader, timer],
        }
    }

    pub fn probe_videos(&self) {
        let _ = self.videos.try_send(());
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::VideosChanged => cx.emit(BgEvent::PhotosChanged),
            Msg::Progress { done, total } => {
                self.since_refresh += 1;
                if self.since_refresh >= REFRESH_EVERY {
                    self.since_refresh = 0;
                    cx.emit(BgEvent::PhotosChanged);
                }
                cx.emit(BgEvent::Status(format!("Reading photo info {done}/{total}…")));
            }
            Msg::FolderDone(folder_id) => {
                let lib = &self.shared.lib;
                if let Ok(Some(earliest)) = lib.earliest_taken_at(folder_id) {
                    let _ = lib.set_folder_year(folder_id, scan::year_of(earliest));
                }
            }
            Msg::EnrichFinished => {
                self.enrich_cancel = None;
                cx.emit(BgEvent::PhotosChanged);
                if !self.queue.lock().unwrap().is_empty() {
                    self.start_enrich();
                } else {
                    self.nice.store(false, Ordering::Relaxed);
                    cx.emit(BgEvent::Status("Thumbnails up to date.".into()));
                }
            }
            Msg::Reconciled(report, session) => {
                let current = self
                    .reconcile_cancel
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &session));
                if !current {
                    return;
                }
                self.reconcile_cancel = None;
                self.last_reconcile = Some(Instant::now());
                if session.load(Ordering::Relaxed) {
                    cx.emit(BgEvent::Status("Library scan cancelled.".into()));
                    return;
                }
                self.probe_videos();
                if !report.updated.is_empty() {
                    self.append(report.updated.clone());
                }
                if report.changed() {
                    self.shared.lib.invalidate_count_cache();
                    cx.emit(BgEvent::LibraryChanged);
                    let mut parts = Vec::new();
                    if !report.added.is_empty() {
                        parts.push(format!("{} added", report.added.len()));
                    }
                    for (n, what) in [
                        (report.missing, "missing"),
                        (report.reappeared, "back"),
                        (report.updated.len(), "changed"),
                        (report.moved, "moved"),
                        (report.removed, "removed"),
                    ] {
                        if n > 0 {
                            parts.push(format!("{n} {what}"));
                        }
                    }
                    cx.emit(BgEvent::Status(format!("Library updated: {}", parts.join(", "))));
                } else {
                    cx.emit(BgEvent::Status("Library is up to date.".into()));
                }
            }
        }
    }

    /// Enrich the photos that are on screen. They go to the front of the list.
    pub fn enqueue_visible(&mut self, ids: Vec<i64>) {
        if ids.is_empty() {
            return;
        }
        {
            let mut q = self.queue.lock().unwrap();
            let present: HashSet<i64> = q.iter().copied().collect();
            for id in ids.into_iter().rev() {
                if !present.contains(&id) {
                    q.push_front(id);
                }
            }
        }
        if self.enrich_cancel.is_none() {
            self.start_enrich();
        }
    }

    fn append(&mut self, ids: Vec<i64>) {
        {
            let mut q = self.queue.lock().unwrap();
            let present: HashSet<i64> = q.iter().copied().collect();
            q.extend(ids.into_iter().filter(|id| !present.contains(id)));
        }
        if self.enrich_cancel.is_none() {
            self.start_enrich();
        }
    }

    /// Enrich the photos of a folder that still need it.
    pub fn enqueue_folder(&mut self, folder_id: i64) {
        let ids = self.shared.lib.photos_needing_enrichment(Some(folder_id)).unwrap_or_default();
        self.append(ids);
    }

    /// Reset a folder and enrich all of its photos again.
    pub fn rescan_folder(&mut self, folder_id: i64) {
        let ids = self.shared.lib.reset_folder_enrichment(folder_id).unwrap_or_default();
        self.append(ids);
    }

    /// Enrich every photo that needs it, slowly. This is Tools > Generate
    /// Thumbnails.
    #[allow(dead_code)]
    pub fn generate_all(&mut self) {
        self.nice.store(true, Ordering::Relaxed);
        let ids = self.shared.lib.photos_needing_enrichment(None).unwrap_or_default();
        {
            let mut q = self.queue.lock().unwrap();
            let present: HashSet<i64> = q.iter().copied().collect();
            q.extend(ids.into_iter().filter(|id| !present.contains(id)));
        }
        if self.enrich_cancel.is_none() {
            self.start_enrich();
        }
    }

    fn start_enrich(&mut self) {
        if self.queue.lock().unwrap().is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.enrich_cancel = Some(cancel.clone());
        let lib = self.shared.lib.clone();
        let gen = self.shared.gen.clone();
        let queue = self.queue.clone();
        let nice = self.nice.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let done = Arc::new(Mutex::new(0usize));
            let seen: Arc<Mutex<HashSet<i64>>> = Arc::default();
            let mut handles = Vec::new();
            for w in 0..ENRICH_WORKERS {
                let (lib, gen, queue, cancel, tx, done, seen, nice) = (
                    lib.clone(),
                    gen.clone(),
                    queue.clone(),
                    cancel.clone(),
                    tx.clone(),
                    done.clone(),
                    seen.clone(),
                    nice.clone(),
                );
                let h = std::thread::Builder::new().name(format!("enrich{w}")).spawn(move || loop {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let (id, left) = {
                        let mut q = queue.lock().unwrap();
                        (q.pop_front(), q.len())
                    };
                    let Some(id) = id else { return };
                    let folder_id = enrich_one(&lib, &gen, id);
                    if nice.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(NICE_SLEEP_MS));
                    }
                    let d = {
                        let mut g = done.lock().unwrap();
                        *g += 1;
                        *g
                    };
                    let _ = tx.send_blocking(Msg::Progress { done: d, total: d + left });
                    if folder_id != 0
                        && !lib.folder_needs_enrichment(folder_id).unwrap_or(true)
                        && seen.lock().unwrap().insert(folder_id)
                    {
                        let _ = tx.send_blocking(Msg::FolderDone(folder_id));
                    }
                });
                if let Ok(h) = h {
                    handles.push(h);
                }
            }
            for h in handles {
                let _ = h.join();
            }
            let _ = tx.send_blocking(Msg::EnrichFinished);
        });
    }

    /// Start a reconcile. `preempt` cancels a running one. `full` ignores the
    /// stored folder mtimes.
    pub fn reconcile(&mut self, preempt: bool, full: bool, cx: &mut Context<Self>) {
        if let Some(c) = &self.reconcile_cancel {
            if !preempt {
                return;
            }
            c.store(true, Ordering::Relaxed);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.reconcile_cancel = Some(cancel.clone());
        if preempt {
            cx.emit(BgEvent::Status("Checking the library…".into()));
        }
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new().name("reconcile".into()).spawn(move || {
            lower_priority();
            let report = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                reconcile::reconcile_all_with(&lib, &cancel, full)
            }))
            .unwrap_or_else(|_| {
                log::error!("reconcile: worker thread panicked");
                Report::default()
            });
            let _ = tx.send_blocking(Msg::Reconciled(report, cancel));
        });
    }
}

fn enrich_one(lib: &Library, gen: &Generator, id: i64) -> i64 {
    use pichouse::db::problems::Problem;
    let p = match lib.photo_by_id(id) {
        Ok(Some(p)) => p,
        _ => return 0,
    };
    if p.is_video || p.scan_state != PhotoScanState::Structured {
        return p.folder_id;
    }
    let _ = lib.set_photo_scan_state(id, PhotoScanState::Enriching);
    match scan::enrich_file_with_image(std::path::Path::new(&p.path)) {
        Some((enr, decoded)) => {
            lib.record_problem((&p).into(), Problem::Read, None);
            let _ = lib.enrich_photo(id, enr.taken_at, enr.width, enr.height, &enr.hash, enr.phash);
            let result = match decoded {
                Some(img) => {
                    lib.record_problem((&p).into(), Problem::Image, None);
                    gen.cache_from_image(&enr.hash, img, p.orientation)
                }
                None => {
                    gen.get(&enr.hash, std::path::Path::new(&p.path), p.orientation).map(|_| ())
                }
            };
            match result {
                Ok(()) => lib.record_problem((&p).into(), Problem::Thumbnail, None),
                Err(e) => lib.record_problem((&p).into(), pichouse::media_check::image_error(&e), Some(&e.to_string())),
            }
        }
        None => {
            lib.record_problem((&p).into(), Problem::Read, Some("Pichouse could not read the image file."));
            let _ = lib.set_photo_scan_state(id, PhotoScanState::Structured);
        }
    }
    p.folder_id
}

/// Give the calling thread a low CPU priority (nice 10) and the idle I/O class.
fn lower_priority() {
    // SAFETY: both calls change only the calling thread. They take no pointers.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        let _ = libc::setpriority(libc::PRIO_PROCESS, tid, 10);
        let _ = libc::syscall(libc::SYS_ioprio_set, 1, tid, 3 << 13);
    }
}
