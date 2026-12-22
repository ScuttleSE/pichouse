//! Face detection jobs: scan, regroup, and model download. Worker threads
//! send `Msg` values through a channel. A task on the GPUI main thread reads
//! the channel and emits `FaceScanEvent` values.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use pichouse::db::{FaceGroup, Library};
use pichouse::face::cluster::{self, ClusterItem};
use pichouse::face::{models, runtime, FacePipeline};
use pichouse::model::Face;
use pichouse::prefs;

use crate::Shared;

/// How many photo ids to pull for one scan session.
const SCAN_BATCH: i64 = 100_000;

/// Regroup and refresh after this many photos, so groups appear during the scan.
const REFRESH_EVERY: usize = 20;

pub enum FaceScanEvent {
    /// Text for the main status bar.
    Status(String),
    /// Faces changed during a scan. Reload the grid, sidebar, and views.
    Refresh,
    /// The scan, regroup, or download finished (also on error or cancel).
    Done,
    /// New photos per existing group, for `FacesView::set_new_counts`.
    NewCounts(HashMap<FaceGroup, i64>),
}

enum Msg {
    Event(FaceScanEvent),
    Finished,
}

pub struct FaceScan {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    cancel: Arc<AtomicBool>,
    running: bool,
    _reader: Task<()>,
}

impl EventEmitter<FaceScanEvent> for FaceScan {}

impl FaceScan {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        FaceScan {
            shared,
            tx,
            cancel: Arc::new(AtomicBool::new(false)),
            running: false,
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
            Msg::Event(ev) => cx.emit(ev),
            Msg::Finished => {
                self.running = false;
                cx.emit(FaceScanEvent::Done);
            }
        }
    }

    /// Start a job. Returns the cancel flag, or None when a job runs.
    fn begin(&mut self, cx: &mut Context<Self>) -> Option<Arc<AtomicBool>> {
        if self.running {
            cx.emit(FaceScanEvent::Status("A face job is already running.".into()));
            return None;
        }
        self.running = true;
        self.cancel = Arc::new(AtomicBool::new(false));
        Some(self.cancel.clone())
    }

    /// Scan all photos that need a face scan. `quiet` hides the "nothing to do"
    /// messages.
    pub fn scan(&mut self, quiet: bool, cx: &mut Context<Self>) {
        let say = |cx: &mut Context<Self>, m: &str| {
            if !quiet {
                cx.emit(FaceScanEvent::Status(m.to_string()));
            }
        };
        let cfg = prefs::load_face_config(&self.shared.lib);
        if !cfg.enabled {
            say(cx, "Face detection is off. Turn it on in Settings → Faces.");
            return;
        }
        if !cfg.models_ready() {
            say(
                cx,
                "The face models are not downloaded. Open Settings → Faces and download them first.",
            );
            return;
        }
        if self.running {
            say(cx, "A face scan is already running.");
            return;
        }
        let lib = self.shared.lib.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { lib.photos_needing_face_scan(SCAN_BATCH) })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(ids) if ids.is_empty() => {
                    if !quiet {
                        cx.emit(FaceScanEvent::Status("No photos need a face scan.".into()));
                    }
                }
                Ok(ids) => this.run(ids, cx),
                Err(e) => {
                    if !quiet {
                        cx.emit(FaceScanEvent::Status(format!("Face scan failed: {e}")));
                    }
                }
            });
        })
        .detach();
    }

    /// Scan an explicit list of photo ids. The caller checks that the config
    /// is enabled and ready.
    pub fn run(&mut self, ids: Vec<i64>, cx: &mut Context<Self>) {
        let cfg = prefs::load_face_config(&self.shared.lib);
        let Some(cancel) = self.begin(cx) else { return };
        cx.emit(FaceScanEvent::Status("Preparing face models…".into()));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // The snapshot lets the finished scan count the photos it added.
            let before_groups = lib.group_photo_ids().unwrap_or_default();
            send(&tx, FaceScanEvent::Status("Preparing ONNX Runtime…".into()));
            if let Err(e) = runtime::ensure_runtime() {
                fail(&tx, &format!("ONNX Runtime download failed: {e}"));
                return;
            }
            if let Err(e) = runtime::init_runtime() {
                fail(&tx, &format!("ONNX Runtime init failed: {e}"));
                return;
            }
            let pipeline =
                match FacePipeline::load(&cfg.detector_path, &cfg.embedding_path, cfg.min_score) {
                    Ok(p) => Arc::new(p),
                    Err(e) => {
                        fail(&tx, &format!("Load models failed: {e}"));
                        return;
                    }
                };

            let total = ids.len();
            send(&tx, FaceScanEvent::Status(format!("Scanning faces 0/{total}…")));

            let done = Arc::new(Mutex::new((0usize, 0usize))); // (done, errors)
            let jobs: Arc<Mutex<VecDeque<i64>>> = Arc::new(Mutex::new(ids.into_iter().collect()));
            let workers = cfg.concurrency.max(1);
            let cfg_params = cfg.cluster_params();
            // Only one worker runs a progressive regroup at a time.
            let reclustering = Arc::new(AtomicBool::new(false));
            // Set when the queue is empty. The final regroup does the same work.
            let queue_empty = Arc::new(AtomicBool::new(false));
            let mut handles = Vec::new();
            for _ in 0..workers {
                let jobs = jobs.clone();
                let pipeline = pipeline.clone();
                let lib = lib.clone();
                let cancel = cancel.clone();
                let done = done.clone();
                let tx = tx.clone();
                let reclustering = reclustering.clone();
                let queue_empty = queue_empty.clone();
                handles.push(std::thread::spawn(move || loop {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let id = jobs.lock().unwrap().pop_front();
                    let Some(id) = id else {
                        queue_empty.store(true, Ordering::Relaxed);
                        return;
                    };
                    let ok = scan_one_photo(&lib, &pipeline, id);
                    let d = {
                        let mut g = done.lock().unwrap();
                        g.0 += 1;
                        if !ok {
                            g.1 += 1;
                        }
                        g.0
                    };
                    send(&tx, FaceScanEvent::Status(format!("Scanning faces {d}/{total}…")));
                    if d % REFRESH_EVERY == 0
                        && reclustering
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        let stop = || {
                            cancel.load(Ordering::Relaxed) || queue_empty.load(Ordering::Relaxed)
                        };
                        if let Err(e) = recluster(&lib, cfg_params, &stop) {
                            log::warn!("progressive clustering: {e}");
                        }
                        reclustering.store(false, Ordering::Release);
                        send(&tx, FaceScanEvent::Refresh);
                    }
                }));
            }
            for h in handles {
                let _ = h.join();
            }

            send(&tx, FaceScanEvent::Status("Grouping faces…".into()));
            if let Err(e) =
                recluster(&lib, cfg.cluster_params(), &|| cancel.load(Ordering::Relaxed))
            {
                log::warn!("clustering: {e}");
            }

            let after_groups = lib.group_photo_ids().unwrap_or_default();
            send(
                &tx,
                FaceScanEvent::NewCounts(new_photo_counts(&before_groups, &after_groups)),
            );

            let (d, e) = *done.lock().unwrap();
            let final_msg = if cancel.load(Ordering::Relaxed) {
                format!("Face scan stopped ({d}/{total} done)")
            } else if e > 0 {
                format!("Face scan complete: {} scanned, {} failed", d - e, e)
            } else {
                format!("Face scan complete: {d} scanned")
            };
            send(&tx, FaceScanEvent::Status(final_msg));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Group all faces again in the background.
    pub fn regroup(&mut self, cx: &mut Context<Self>) {
        let params = prefs::load_face_config(&self.shared.lib).cluster_params();
        let Some(cancel) = self.begin(cx) else { return };
        cx.emit(FaceScanEvent::Status("Grouping faces…".into()));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = recluster(&lib, params, &|| cancel.load(Ordering::Relaxed));
            match res {
                Ok(()) => send(&tx, FaceScanEvent::Status("Faces grouped.".into())),
                Err(e) => send(&tx, FaceScanEvent::Status(format!("Grouping failed: {e}"))),
            }
            send(&tx, FaceScanEvent::Refresh);
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Download the ONNX Runtime and the selected face models. Save their
    /// paths in the settings.
    pub fn download_models(&mut self, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let get = |key: &str, default: &str| lib.get_setting(key, default).unwrap_or_else(|_| default.to_string());
        let detector_id = get(prefs::KEY_FACE_DETECTOR_ID, models::DEFAULT_DETECTOR_ID);
        let embedding_id = get(prefs::KEY_FACE_EMBEDDING_ID, models::DEFAULT_EMBEDDING_ID);
        if self.begin(cx).is_none() {
            return;
        }
        cx.emit(FaceScanEvent::Status("Downloading face models…".into()));
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let stop = |tx: &async_channel::Sender<Msg>, m: String| {
                send(tx, FaceScanEvent::Status(m));
                let _ = tx.send_blocking(Msg::Finished);
            };
            send(&tx, FaceScanEvent::Status("Downloading ONNX Runtime…".into()));
            let t = tx.clone();
            if let Err(e) = runtime::ensure_runtime_progress(&|p| progress(&t, "ONNX Runtime", p)) {
                stop(&tx, format!("ONNX Runtime download failed: {e}"));
                return;
            }
            send(&tx, FaceScanEvent::Status("Downloading detector model…".into()));
            let t = tx.clone();
            let det = match models::ensure_model_progress(&detector_id, &|p| {
                progress(&t, "detector model", p)
            }) {
                Ok(p) => p,
                Err(e) => {
                    stop(&tx, format!("Detector download failed: {e}"));
                    return;
                }
            };
            send(&tx, FaceScanEvent::Status("Downloading embedding model…".into()));
            let t = tx.clone();
            let emb = match models::ensure_model_progress(&embedding_id, &|p| {
                progress(&t, "embedding model", p)
            }) {
                Ok(p) => p,
                Err(e) => {
                    stop(&tx, format!("Embedding download failed: {e}"));
                    return;
                }
            };
            let dim = models::entry(&embedding_id).map(|e| e.embedding_dim).unwrap_or(0);

            let _ = lib.set_setting(prefs::KEY_FACE_DETECTOR_ID, &detector_id);
            let _ = lib.set_setting(prefs::KEY_FACE_EMBEDDING_ID, &embedding_id);
            let _ = lib.set_setting(prefs::KEY_FACE_DETECTOR_PATH, &det.to_string_lossy());
            let _ = lib.set_setting(prefs::KEY_FACE_EMBEDDING_PATH, &emb.to_string_lossy());
            let _ = lib.set_setting(prefs::KEY_FACE_EMBEDDING_DIM, &dim.to_string());
            stop(&tx, "Face models ready.".into());
        });
    }
}

fn send(tx: &async_channel::Sender<Msg>, ev: FaceScanEvent) {
    let _ = tx.send_blocking(Msg::Event(ev));
}

fn progress(tx: &async_channel::Sender<Msg>, what: &str, p: f64) {
    if p >= 0.0 {
        send(
            tx,
            FaceScanEvent::Status(format!("Downloading {what}… {:.0}%", p * 100.0)),
        );
    }
}

/// Send the failure sequence to the UI thread.
fn fail(tx: &async_channel::Sender<Msg>, msg: &str) {
    send(tx, FaceScanEvent::Status(format!("Face detection unavailable: {msg}")));
    let _ = tx.send_blocking(Msg::Finished);
}

/// For each group present before the scan, count the photos in it now that
/// were not in it before. Groups the scan did not touch, and groups that did
/// not exist before the scan, are left out.
fn new_photo_counts(
    before: &HashMap<FaceGroup, HashSet<i64>>,
    after: &HashMap<FaceGroup, HashSet<i64>>,
) -> HashMap<FaceGroup, i64> {
    let mut out = HashMap::new();
    for (group, before_photos) in before {
        let added = match after.get(group) {
            Some(after_photos) => after_photos.difference(before_photos).count(),
            None => 0,
        };
        if added > 0 {
            out.insert(*group, added as i64);
        }
    }
    out
}

/// Detect and store faces for one photo. Returns whether it succeeded.
fn scan_one_photo(lib: &Library, pipeline: &FacePipeline, id: i64) -> bool {
    let p = match lib.photo_by_id(id) {
        Ok(Some(p)) if !p.is_video => p,
        _ => return false,
    };
    // Detect on the oriented image, capped to 1600 px on the long side.
    let (rgb, w, h) = match pichouse::thumb::decode_oriented_rgb(
        std::path::Path::new(&p.path),
        p.orientation,
        1600,
    ) {
        Ok(v) => v,
        Err(_) => {
            let _ = lib.set_face_scan_state(id, 3);
            return false;
        }
    };
    let faces = match pipeline.detect_and_embed(&rgb, w, h) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("detect {}: {e}", p.filename);
            let _ = lib.set_face_scan_state(id, 3);
            return false;
        }
    };
    let rows: Vec<Face> = faces
        .iter()
        .map(|f| Face {
            photo_id: id,
            bbox_x: f.bbox_x,
            bbox_y: f.bbox_y,
            bbox_w: f.bbox_w,
            bbox_h: f.bbox_h,
            landmarks: f.landmarks.clone(),
            embedding: f.embedding.clone(),
            det_score: f.det_score,
            ..Default::default()
        })
        .collect();
    if let Err(e) = lib.replace_faces_for_photo(id, &rows) {
        log::warn!("store faces {}: {e}", p.filename);
        let _ = lib.set_face_scan_state(id, 3);
        return false;
    }
    true
}

/// Group every embedded face in the library. Person-assigned faces anchor
/// stable clusters. When `stop` returns true, nothing is written.
fn recluster(
    lib: &Library,
    params: cluster::ClusterParams,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    let rows = lib.faces_for_clustering().map_err(|e| format!("read faces: {e}"))?;
    if rows.is_empty() {
        return Ok(());
    }
    let rejections = lib.face_rejection_map().unwrap_or_default();
    let items: Vec<ClusterItem> = rows
        .into_iter()
        .map(|(face_id, cluster_id, person_id, embedding)| ClusterItem {
            face_id,
            embedding,
            cluster_id,
            person_id,
            rejected: rejections.get(&face_id).cloned().unwrap_or_default(),
        })
        .collect();
    let Some(assignments) = cluster::cluster_with_stop(&items, params, 1i64, stop) else {
        return Ok(());
    };
    let pairs: Vec<(i64, i64)> = assignments.into_iter().map(|a| (a.face_id, a.cluster_id)).collect();
    lib.set_face_clusters(&pairs).map_err(|e| format!("write clusters: {e}"))?;
    Ok(())
}
