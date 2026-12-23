//! Import local metadata, generate fingerprints, or identify videos via the live
//! stashdb.org API (Phase 4). A worker thread sends `Msg` values. A GPUI
//! task reads them and emits `StashEvent` values, the same bridge pattern
//! as `src/ui/ptrjobs.rs`. See issue #42 on the "Stash metadata backfill"
//! Gitea milestone.
//!
//! Fingerprint import, generation and online identification support cancellation.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::*;
use pichouse::db::{FingerprintScope, Library, LookupMode};
use pichouse::prefs;
use pichouse::stashapp_db;
use pichouse::stashbox::backfill::{self, BackfillPhase};
use pichouse::stashbox::client::Client;

use crate::Shared;

pub enum StashEvent {
    /// Progress or result text, for the shared status bar.
    Status(String),
    /// A local-import or API-backfill run finished. The properties panel
    /// and the review queue should refresh.
    Done,
}

enum Msg {
    Status(String),
    Finished,
}

pub struct StashJobs {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    running: bool,
    fingerprint_cancel: Option<(Arc<AtomicBool>, &'static str)>,
    _reader: Task<()>,
}

impl EventEmitter<StashEvent> for StashJobs {}

impl StashJobs {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        StashJobs { shared, tx, running: false, fingerprint_cancel: None, _reader: reader }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Status(t) => cx.emit(StashEvent::Status(t)),
            Msg::Finished => {
                self.running = false;
                self.fingerprint_cancel = None;
                cx.emit(StashEvent::Done);
            }
        }
    }

    /// Start a job. Returns `false` (and emits a status message) when one
    /// already runs.
    fn begin(&mut self, cx: &mut Context<Self>) -> bool {
        if self.running {
            cx.emit(StashEvent::Status("A Stash job runs. Wait for it to finish.".into()));
            return false;
        }
        self.running = true;
        true
    }

    pub fn fingerprint_cancel(&self) -> Option<(Arc<AtomicBool>, &'static str)> {
        self.fingerprint_cancel.clone()
    }

    pub fn generate_fingerprints(&mut self, scopes: Vec<FingerprintScope>, cx: &mut Context<Self>) {
        if !self.begin(cx) { return; }
        let cancel = Arc::new(AtomicBool::new(false));
        self.fingerprint_cancel = Some((cancel.clone(), "Cancel fingerprints"));
        cx.emit(StashEvent::Status("Finding videos without Stash fingerprints…".into()));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = generate_local(&lib, &scopes, &cancel, &tx);
            let text = result.unwrap_or_else(|e| format!("Fingerprint generation stopped: {e}"));
            let _ = tx.send_blocking(Msg::Status(text));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Import file fingerprints and scene metadata from the same read-only database.
    pub fn import_local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.shared.lib.get_setting(prefs::KEY_STASH_DB_PATH, "").unwrap_or_default();
        if !saved.trim().is_empty() && Path::new(&saved).is_file() {
            self.run_local_import(PathBuf::from(saved), cx);
            return;
        }
        let shared = self.shared.clone();
        let me = cx.entity().downgrade();
        crate::sidebar_dialogs::input_dialog(
            window,
            cx,
            "Stash Database",
            "Import",
            saved,
            Rc::new(move |text, cx| {
                let path = text.trim().to_string();
                if path.is_empty() {
                    return;
                }
                let _ = shared.lib.set_setting(prefs::KEY_STASH_DB_PATH, &path);
                let _ = me.update(cx, |this, cx| this.run_local_import(PathBuf::from(path), cx));
            }),
        );
    }

    fn run_local_import(&mut self, db_path: PathBuf, cx: &mut Context<Self>) {
        if !self.begin(cx) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.fingerprint_cancel = Some((cancel.clone(), "Cancel Stash import"));
        cx.emit(StashEvent::Status("Reading fingerprints and metadata from Stash…".into()));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = (|| -> Result<String, String> {
                let cancelled = || cancel.load(Ordering::Relaxed) || tx.is_closed();
                let files = stashapp_db::read_file_fingerprints(&db_path).map_err(|e| e.to_string())?;
                if cancelled() { return Ok("Stash import cancelled.".into()); }
                let scenes = stashapp_db::read_identified_scenes(&db_path).map_err(|e| e.to_string())?;
                // Check files independently so earlier scene matches do not hide missing fingerprints.
                let hashes = lib.import_stash_fingerprints(&files, &cancelled, |done, total| {
                    let text = if done == total {
                        "Saving Stash fingerprints…".to_string()
                    } else {
                        format!("Checking Stash fingerprints: {done}/{total}")
                    };
                    let _ = tx.send_blocking(Msg::Status(text));
                }).map_err(|e| e.to_string())?;
                let total = scenes.len();
                let stats = lib.import_stash_scenes_cancellable(
                    &scenes, |lib, p| tie_break_phash(lib, p, &cancelled), &cancelled,
                    |done, total| {
                        if done == 1 || done % 100 == 0 || done == total {
                            let _ = tx.send_blocking(Msg::Status(format!("Matching {done}/{total} from Stash")));
                        }
                    },
                ).map_err(|e| e.to_string())?;
                if cancelled() {
                    return Ok(format!("Stash import cancelled. Saved {} fingerprints and {} matches.", hashes.matched, stats.matched));
                }
                Ok(format!(
                    "Stash: {} new fingerprints, {} unchanged. Scenes: {}/{total} new, {} existing, {} missing, {} ambiguous.",
                    hashes.matched, hashes.already_matched, stats.matched, stats.already_matched,
                    stats.skipped_no_candidate, stats.skipped_ambiguous
                ))
            })();
            let text = r.unwrap_or_else(|e| format!("Stash import error: {e}"));
            let _ = tx.send_blocking(Msg::Status(text));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Keep the original selection while the user enters the API key.
    pub fn backfill_remaining(&mut self, scopes: Vec<FingerprintScope>, mode: LookupMode, window: &mut Window, cx: &mut Context<Self>) {
        let retry = mode == LookupMode::Retry;
        let action = if retry { "Retry" } else { "Identify" };
        let key = self.shared.lib.get_setting(prefs::KEY_STASHDB_API_KEY, "").unwrap_or_default();
        if !key.trim().is_empty() {
            let me = cx.entity().downgrade();
            let target = if matches!(scopes.as_slice(), [FingerprintScope::Library]) {
                "the entire library"
            } else {
                "the sidebar selection"
            };
            let text = if retry {
                format!("Send fingerprints to stashdb.org for previous misses, rejections and API errors in {target}? This bypasses the 30-day wait.")
            } else {
                format!("Pichouse will send fingerprints for eligible videos in {target} to stashdb.org. It skips misses and rejections for 30 days.")
            };
            crate::sidebar_dialogs::confirm_dialog(window, cx, "StashDB identification", text,
                action, Rc::new(move |_, cx| {
                    let _ = me.update(cx, |this, cx| this.run_backfill(key.clone(), scopes.clone(), mode, cx));
                }));
            return;
        }
        let shared = self.shared.clone();
        let me = cx.entity().downgrade();
        crate::sidebar_dialogs::input_dialog(
            window,
            cx,
            if matches!(scopes.as_slice(), [FingerprintScope::Library]) {
                "StashDB API key for the entire library"
            } else {
                "StashDB API key for the sidebar selection"
            },
            action,
            String::new(),
            Rc::new(move |text, cx| {
                let key = text.trim().to_string();
                if key.is_empty() {
                    return;
                }
                let _ = shared.lib.set_setting(prefs::KEY_STASHDB_API_KEY, &key);
                let _ = me.update(cx, |this, cx| this.run_backfill(key, scopes.clone(), mode, cx));
            }),
        );
    }

    fn run_backfill(&mut self, api_key: String, scopes: Vec<FingerprintScope>, mode: LookupMode, cx: &mut Context<Self>) {
        if !self.begin(cx) {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.fingerprint_cancel = Some((cancel.clone(), "Cancel identification"));
        cx.emit(StashEvent::Status("Finding unmatched videos…".into()));
        let lib = self.shared.lib.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = (|| -> Result<String, String> {
                let client = Client::new(&api_key).map_err(|e| e.to_string())?;
                let cancelled = || cancel.load(Ordering::Relaxed) || tx.is_closed();
                let stats = backfill::run(&lib, &client, &scopes, mode, &cancelled, |phase, done, total| {
                    let label = match phase {
                        BackfillPhase::Hashing => "Hashing",
                        BackfillPhase::Matching => "Matching",
                    };
                    let _ = tx.send_blocking(Msg::Status(format!("{label} {done}/{total}")));
                });
                if cancelled() {
                    return Ok("Identification cancelled. Saved fingerprints and matches remain available.".into());
                }
                let stats = stats?;
                Ok(format!(
                    "StashDB: {} pending review, {} unmatched, {} hash errors, {} without duration.",
                    stats.matched, stats.unmatched, stats.hash_errors, stats.missing_duration
                ))
            })();
            let text = r.unwrap_or_else(|e| format!("stashdb.org error: {e}"));
            let _ = tx.send_blocking(Msg::Status(text));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }
}

fn generate_local(
    lib: &Library,
    scopes: &[FingerprintScope],
    cancel: &AtomicBool,
    tx: &async_channel::Sender<Msg>,
) -> pichouse::db::Result<String> {
    let cancelled = || cancel.load(Ordering::Relaxed) || tx.is_closed();
    let videos = lib.videos_needing_stash_fingerprint(scopes, &cancelled)?;
    let total = videos.len();
    let mut saved = 0;
    let mut skipped = 0;
    for (i, (photo, duration)) in videos.into_iter().enumerate() {
        if cancelled() { break; }
        let _ = tx.send_blocking(Msg::Status(format!("Stash fingerprints: {i}/{total} complete, {skipped} skipped")));
        let result = pichouse_playback::stashphash::video_phash_cancellable(
            Path::new(&photo.path), duration, &cancelled,
        );
        if cancelled() { break; }
        match result {
            Ok(hash) if lib.save_stash_fingerprint(&photo, hash)? => saved += 1,
            Ok(_) => skipped += 1,
            Err(e) => {
                log::warn!("Stash fingerprint for video {}: {e:#}", photo.id);
                skipped += 1;
            }
        }
    }
    let state = if cancelled() { "cancelled" } else { "complete" };
    Ok(format!("Stash fingerprints {state}: {saved} saved, {skipped} skipped out of {total} eligible videos."))
}

/// A candidate's stash-box phash for [`Library::import_stash_scenes`]'s
/// ambiguous-match tie-break: cached in `video_metadata.stash_phash` if
/// already known, computed and cached on a miss.
fn tie_break_phash(lib: &Library, photo: &pichouse::model::Photo, cancelled: &dyn Fn() -> bool) -> Option<u64> {
    if let Ok(Some(h)) = lib.cached_stash_phash(photo.id) {
        return Some(h);
    }
    let duration_ms = lib
        .video_durations(std::iter::once(photo))
        .ok()?
        .get(&photo.id)
        .copied()
        .unwrap_or(0);
    let h = pichouse_playback::stashphash::video_phash_cancellable(
        Path::new(&photo.path), duration_ms, cancelled,
    ).ok()?;
    let _ = lib.set_stash_phash(photo.id, h);
    Some(h)
}
