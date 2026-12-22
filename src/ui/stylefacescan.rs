//! Stylised face detection: background worker session over photos.
//!
//! A coordinator thread prepares the shared ONNX Runtime and the stylised
//! models. Then a worker pool detects and embeds faces. Workers send `Msg`
//! values through a channel. A task on the GPUI main thread reads the channel
//! and emits `StyleScanEvent` values.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use pichouse::db::Library;
use pichouse::face::runtime;
use pichouse::model::StyleFace;
use pichouse::prefs;
use pichouse::styleface::incremental::{assign_new, group_noise, CentroidIndex};
use pichouse::styleface::{models, StyleFaceConfig, StyleFacePipeline};

use crate::Shared;

const SCAN_BATCH: i64 = 100_000;
const REFRESH_EVERY: usize = 20;

enum Msg {
    Status(String),
    Refresh,
    Done,
}

pub enum StyleScanEvent {
    /// Text for the main status bar.
    Status(String),
    /// Faces changed during a job. Reload the grid, sidebar, and views.
    Refresh,
    /// The job finished (also on error or cancel).
    Done,
}

pub struct StyleFaceScan {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    cancel: Option<Arc<AtomicBool>>,
    _reader: Task<()>,
}

impl EventEmitter<StyleScanEvent> for StyleFaceScan {}

impl StyleFaceScan {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        StyleFaceScan {
            shared,
            tx,
            cancel: None,
            _reader: reader,
        }
    }

    pub fn is_running(&self) -> bool {
        self.cancel.is_some()
    }

    pub fn cancel(&mut self) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Relaxed);
        }
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Status(s) => cx.emit(StyleScanEvent::Status(s)),
            Msg::Refresh => cx.emit(StyleScanEvent::Refresh),
            Msg::Done => {
                self.cancel = None;
                cx.emit(StyleScanEvent::Done);
            }
        }
    }

    fn begin(&mut self) -> Arc<AtomicBool> {
        let c = Arc::new(AtomicBool::new(false));
        self.cancel = Some(c.clone());
        c
    }

    /// Scan all photos that need a stylised face scan. With `quiet`, a
    /// message appears only when a job starts or fails.
    pub fn scan(&mut self, quiet: bool, cx: &mut Context<Self>) {
        let cfg = prefs::load_styleface_config(&self.shared.lib);
        let note = |cx: &mut Context<Self>, s: &str| {
            if !quiet {
                cx.emit(StyleScanEvent::Status(s.to_string()));
            }
        };
        if !cfg.enabled {
            note(
                cx,
                "Stylised face detection is off. Turn it on in Settings → Characters.",
            );
            return;
        }
        if !cfg.models_ready() {
            note(
                cx,
                "The stylised face models are not downloaded. Open Settings → Characters and download them first.",
            );
            return;
        }
        if self.is_running() {
            note(cx, "A stylised face scan is already running.");
            return;
        }
        let ids = match self.shared.lib.photos_needing_style_face_scan(SCAN_BATCH) {
            Ok(v) => v,
            Err(e) => {
                note(cx, &format!("Stylised face scan failed: {e}"));
                return;
            }
        };
        if ids.is_empty() {
            note(cx, "No photos need a stylised face scan.");
            return;
        }
        self.run(ids, cx);
    }

    /// Scan an explicit list of photo ids. The config comes from the settings.
    pub fn run(&mut self, ids: Vec<i64>, cx: &mut Context<Self>) {
        if self.is_running() {
            cx.emit(StyleScanEvent::Status(
                "A stylised face scan is already running.".into(),
            ));
            return;
        }
        let cfg = prefs::load_styleface_config(&self.shared.lib);
        let cancel = self.begin();
        cx.emit(StyleScanEvent::Status(
            "Preparing stylised face models…".into(),
        ));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || scan_worker(lib, cfg, ids, cancel, tx));
    }

    /// Group the faces again after a manual correction. New faces join the
    /// nearest group. Noise faces then form new groups.
    pub fn regroup(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            cx.emit(StyleScanEvent::Status(
                "A stylised face job is already running.".into(),
            ));
            return;
        }
        let cancel = self.begin();
        cx.emit(StyleScanEvent::Status("Regrouping stylised faces…".into()));
        let lib = self.shared.lib.clone();
        let params = prefs::load_styleface_config(&lib).cluster_params();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            match CentroidIndex::load(&lib, &move || cancel.load(Ordering::Relaxed)) {
                Ok(Some(mut idx)) => {
                    if let Err(e) = assign_new(&lib, &mut idx, params) {
                        log::warn!("style grouping: {e}");
                    }
                }
                Ok(None) => {}
                Err(e) => log::warn!("style centroids: {e}"),
            }
            if let Err(e) = group_noise(&lib, params) {
                log::warn!("style noise grouping: {e}");
            }
            let _ = tx.send_blocking(Msg::Refresh);
            let _ = tx.send_blocking(Msg::Status("Stylised faces regrouped.".into()));
            let _ = tx.send_blocking(Msg::Done);
        });
    }

    /// Group every unnamed stylised face again with one full HDBSCAN pass.
    /// This can take hours. A cancel discards the result when the pass ends.
    pub fn full_regroup(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            cx.emit(StyleScanEvent::Status(
                "A stylised face scan or regroup is already running.".into(),
            ));
            return;
        }
        let cancel = self.begin();
        cx.emit(StyleScanEvent::Status(
            "Full regroup of stylised faces…".into(),
        ));
        let lib = self.shared.lib.clone();
        let params = prefs::load_styleface_config(&lib).cluster_params();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let msg = match full_recluster(&lib, params, &cancel) {
                Ok(true) => "Full regroup of stylised faces complete".to_string(),
                Ok(false) => "Full regroup of stylised faces stopped".to_string(),
                Err(e) => format!("Full regroup failed: {e}"),
            };
            let _ = tx.send_blocking(Msg::Refresh);
            let _ = tx.send_blocking(Msg::Status(msg));
            let _ = tx.send_blocking(Msg::Done);
        });
    }

    /// Download the ONNX Runtime and the two selected stylised models. Write
    /// the paths and the embedding dimension into the settings.
    pub fn download_models(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            cx.emit(StyleScanEvent::Status(
                "A stylised face job is already running.".into(),
            ));
            return;
        }
        let lib = self.shared.lib.clone();
        let detector_id = lib
            .get_setting(prefs::KEY_STYLEFACE_DETECTOR_ID, models::DEFAULT_DETECTOR_ID)
            .unwrap_or_else(|_| models::DEFAULT_DETECTOR_ID.to_string());
        let embedding_id = lib
            .get_setting(
                prefs::KEY_STYLEFACE_EMBEDDING_ID,
                models::DEFAULT_EMBEDDING_ID,
            )
            .unwrap_or_else(|_| models::DEFAULT_EMBEDDING_ID.to_string());
        self.begin();
        cx.emit(StyleScanEvent::Status(
            "Downloading stylised face models…".into(),
        ));
        let tx = self.tx.clone();
        std::thread::spawn(move || download_worker(lib, detector_id, embedding_id, tx));
    }
}

fn say(tx: &async_channel::Sender<Msg>, s: impl Into<String>) {
    let _ = tx.send_blocking(Msg::Status(s.into()));
}

fn fail(tx: &async_channel::Sender<Msg>, msg: &str) {
    say(tx, format!("Stylised face detection unavailable: {msg}"));
    let _ = tx.send_blocking(Msg::Done);
}

fn pct(p: f64) -> String {
    format!("{}%", (p * 100.0).round() as i64)
}

fn scan_worker(
    lib: Arc<Library>,
    cfg: StyleFaceConfig,
    ids: Vec<i64>,
    cancel: Arc<AtomicBool>,
    tx: async_channel::Sender<Msg>,
) {
    say(&tx, "Preparing ONNX Runtime…");
    if let Err(e) = runtime::ensure_runtime() {
        fail(&tx, &format!("ONNX Runtime download failed: {e}"));
        return;
    }
    if let Err(e) = runtime::init_runtime() {
        fail(&tx, &format!("ONNX Runtime init failed: {e}"));
        return;
    }
    let pipeline =
        match StyleFacePipeline::load(&cfg.detector_path, &cfg.embedding_path, cfg.min_score) {
            Ok(p) => Arc::new(p),
            Err(e) => {
                fail(&tx, &format!("Load models failed: {e}"));
                return;
            }
        };

    let total = ids.len();
    let done = Arc::new(Mutex::new((0usize, 0usize)));
    let jobs: Arc<Mutex<VecDeque<i64>>> = Arc::new(Mutex::new(ids.into_iter().collect()));
    let workers = cfg.concurrency.max(1);
    let cfg_params = cfg.cluster_params();

    // Read the group centroids one time. A full HDBSCAN pass over a large
    // library takes hours, so the scan only puts each new face into the
    // nearest existing group.
    say(&tx, "Reading character groups…");
    let index = {
        let cancel = cancel.clone();
        match CentroidIndex::load(&lib, &move || cancel.load(Ordering::Relaxed)) {
            Ok(Some(i)) => Some(Arc::new(Mutex::new(i))),
            Ok(None) => None,
            Err(e) => {
                log::warn!("style centroids: {e}");
                None
            }
        }
    };
    say(&tx, format!("Scanning stylised faces 0/{total}…"));
    let mut handles = Vec::new();
    for _ in 0..workers {
        let jobs = jobs.clone();
        let pipeline = pipeline.clone();
        let lib = lib.clone();
        let cancel = cancel.clone();
        let done = done.clone();
        let tx = tx.clone();
        let index = index.clone();
        handles.push(std::thread::spawn(move || loop {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let id = jobs.lock().unwrap().pop_front();
            let Some(id) = id else { return };

            let ok = scan_one_photo(&lib, &pipeline, id);

            let d = {
                let mut g = done.lock().unwrap();
                g.0 += 1;
                if !ok {
                    g.1 += 1;
                }
                g.0
            };
            say(
                &tx,
                format!(
                    "Scanning stylised faces {d}/{total} ({})…",
                    pct(d as f64 / total as f64)
                ),
            );

            if d % REFRESH_EVERY == 0 {
                if let Some(index) = &index {
                    // try_lock: a worker that finds the lock taken skips this
                    // round. The next round or the final pass groups the faces.
                    if let Ok(mut idx) = index.try_lock() {
                        match assign_new(&lib, &mut idx, cfg_params) {
                            Ok(n) if n > 0 => {
                                let _ = tx.send_blocking(Msg::Refresh);
                            }
                            Ok(_) => {}
                            Err(e) => log::warn!("progressive style grouping: {e}"),
                        }
                    }
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }

    if let Some(index) = &index {
        say(&tx, "Grouping stylised faces…");
        if let Err(e) = assign_new(&lib, &mut index.lock().unwrap(), cfg_params) {
            log::warn!("style grouping: {e}");
        }
    }

    let (d, e) = *done.lock().unwrap();
    let final_msg = if cancel.load(Ordering::Relaxed) {
        format!("Stylised face scan stopped ({d}/{total} done)")
    } else if e > 0 {
        format!("Stylised face scan complete: {} scanned, {} failed", d - e, e)
    } else {
        format!("Stylised face scan complete: {d} scanned")
    };
    let _ = tx.send_blocking(Msg::Refresh);
    say(&tx, final_msg);
    let _ = tx.send_blocking(Msg::Done);
}

fn scan_one_photo(lib: &Library, pipeline: &StyleFacePipeline, id: i64) -> bool {
    let p = match lib.photo_by_id(id) {
        Ok(Some(p)) if !p.is_video => p,
        _ => return false,
    };
    let (rgb, w, h) = match pichouse::thumb::decode_oriented_rgb(
        std::path::Path::new(&p.path),
        p.orientation,
        1600,
    ) {
        Ok(v) => v,
        Err(_) => {
            let _ = lib.set_style_face_scan_state(id, 3);
            return false;
        }
    };

    let faces = match pipeline.detect_and_embed(&rgb, w, h) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("style detect {}: {e}", p.filename);
            let _ = lib.set_style_face_scan_state(id, 3);
            return false;
        }
    };

    let rows: Vec<StyleFace> = faces
        .iter()
        .map(|f| StyleFace {
            photo_id: id,
            bbox_x: f.bbox_x,
            bbox_y: f.bbox_y,
            bbox_w: f.bbox_w,
            bbox_h: f.bbox_h,
            embedding: f.embedding.clone(),
            det_score: f.det_score,
            ..Default::default()
        })
        .collect();
    if let Err(e) = lib.replace_style_faces_for_photo(id, &rows) {
        log::warn!("store faces {}: {e}", p.filename);
        let _ = lib.set_style_face_scan_state(id, 3);
        return false;
    }
    true
}

fn download_worker(
    lib: Arc<Library>,
    detector_id: String,
    embedding_id: String,
    tx: async_channel::Sender<Msg>,
) {
    say(&tx, "Downloading ONNX Runtime…");
    {
        let tx = tx.clone();
        if let Err(e) = runtime::ensure_runtime_progress(&|p| {
            say(&tx, format!("Downloading ONNX Runtime… {}", pct(p)));
        }) {
            fail(&tx, &format!("ONNX Runtime download failed: {e}"));
            return;
        }
    }
    say(&tx, "Downloading detector model…");
    let det = {
        let tx = tx.clone();
        match models::ensure_model_progress(&detector_id, &|p| {
            say(&tx, format!("Downloading detector model… {}", pct(p)));
        }) {
            Ok(p) => p,
            Err(e) => {
                fail(&tx, &format!("Detector download failed: {e}"));
                return;
            }
        }
    };
    say(&tx, "Downloading embedding model…");
    let emb = {
        let tx = tx.clone();
        match models::ensure_model_progress(&embedding_id, &|p| {
            say(&tx, format!("Downloading embedding model… {}", pct(p)));
        }) {
            Ok(p) => p,
            Err(e) => {
                fail(&tx, &format!("Embedding download failed: {e}"));
                return;
            }
        }
    };
    let dim = models::entry(&embedding_id)
        .map(|e| e.embedding_dim)
        .unwrap_or(0);

    // A new embedding model changes the vector size. Old vectors do not fit.
    // Clear all stylised face data so the next scan computes them again.
    let old_embedding_id = lib
        .get_setting(prefs::KEY_STYLEFACE_EMBEDDING_ID, "")
        .unwrap_or_default();
    if old_embedding_id != embedding_id {
        let _ = lib.delete_all_style_face_data();
    }

    let _ = lib.set_setting(prefs::KEY_STYLEFACE_DETECTOR_ID, &detector_id);
    let _ = lib.set_setting(prefs::KEY_STYLEFACE_EMBEDDING_ID, &embedding_id);
    let _ = lib.set_setting(prefs::KEY_STYLEFACE_DETECTOR_PATH, &det.to_string_lossy());
    let _ = lib.set_setting(prefs::KEY_STYLEFACE_EMBEDDING_PATH, &emb.to_string_lossy());
    let _ = lib.set_setting(prefs::KEY_STYLEFACE_EMBEDDING_DIM, &dim.to_string());

    say(&tx, "Stylised face models ready.");
    let _ = tx.send_blocking(Msg::Done);
}

/// Run HDBSCAN over every stylised face. Returns `Ok(false)` when `cancel`
/// is set, and then writes nothing.
fn full_recluster(
    lib: &Library,
    params: pichouse::styleface::cluster::ClusterParams,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    use pichouse::styleface::cluster::{self, ClusterItem};
    let rows = lib
        .style_faces_for_clustering()
        .map_err(|e| format!("read style faces: {e}"))?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let rejections = lib.style_face_rejection_map().unwrap_or_default();
    let items: Vec<ClusterItem> = rows
        .into_iter()
        .map(|(face_id, _cluster_id, character_id, embedding)| ClusterItem {
            face_id,
            embedding,
            character_id,
            rejected: rejections.get(&face_id).cloned().unwrap_or_default(),
        })
        .collect();
    let pairs: Vec<(i64, i64)> = cluster::cluster(&items, params, 1)
        .into_iter()
        .map(|a| (a.face_id, a.cluster_id))
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    lib.set_style_face_clusters(&pairs)
        .map_err(|e| format!("write clusters: {e}"))?;
    Ok(true)
}
