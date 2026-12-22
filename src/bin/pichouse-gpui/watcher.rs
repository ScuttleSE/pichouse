//! inotify fast path for library freshness (local folders only).
//!
//! The watcher sees local changes in the library roots and reconciles the
//! changed folders soon after. The periodic reconcile stays the reliable
//! path. inotify does not see changes that other machines make on a network
//! mount. When a watch cannot be added, the periodic reconcile covers that
//! root.
//!
//! A burst of events (for example a bulk copy) is collected for a short time.
//! Then a background thread reconciles each changed folder.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use notify::{RecursiveMode, Watcher};
use pichouse::db::Library;

/// How long to collect events before the reconcile.
const DEBOUNCE: Duration = Duration::from_millis(1500);

/// Start to watch all library roots. The returned channel gets one message
/// after each batch that changed the library.
pub fn start(lib: Arc<Library>) -> async_channel::Receiver<()> {
    let (tx, rx) = async_channel::unbounded::<()>();
    // The inotify backend walks the whole tree to add the watches. That can
    // take many seconds, so it runs on its own thread, not the UI thread.
    std::thread::spawn(move || {
        let roots: Vec<String> = match lib.library_folders() {
            Ok(r) => r.into_iter().map(|r| r.path).collect(),
            Err(_) => return,
        };
        if roots.is_empty() {
            return;
        }
        let (raw_tx, raw_rx) = mpsc::channel::<PathBuf>();
        let mut watcher = match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res {
                for path in event.paths {
                    let dir = if path.is_dir() {
                        path
                    } else {
                        path.parent().map(|p| p.to_path_buf()).unwrap_or(path)
                    };
                    let _ = raw_tx.send(dir);
                }
            }
        }) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("file watcher unavailable ({e}). The periodic reconcile covers the library.");
                return;
            }
        };
        let mut any = false;
        for path in &roots {
            match watcher.watch(std::path::Path::new(path), RecursiveMode::Recursive) {
                Ok(()) => any = true,
                Err(e) => log::warn!("cannot watch {path} ({e}). The periodic reconcile covers it."),
            }
        }
        if !any {
            return;
        }
        log::debug!("watcher: watching {} roots", roots.len());
        // This thread owns the watcher. The watcher stops when it is dropped.
        while let Ok(first) = raw_rx.recv() {
            let mut batch: HashSet<PathBuf> = HashSet::new();
            batch.insert(first);
            let deadline = Instant::now() + DEBOUNCE;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                match raw_rx.recv_timeout(left) {
                    Ok(p) => {
                        batch.insert(p);
                    }
                    Err(_) => break,
                }
            }
            let mut changed = false;
            for dir in &batch {
                if pichouse::reconcile::reconcile_one_dir(&lib, dir).changed() {
                    changed = true;
                }
            }
            log::debug!("watcher: {} folders reconciled, changed = {changed}", batch.len());
            if changed && tx.send_blocking(()).is_err() {
                break;
            }
        }
        drop(watcher);
    });
    rx
}
