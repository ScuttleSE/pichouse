//! Library freshness: reconcile the database against what is on disk.
//!
//! Reconciliation is the reliable core of freshness. It lists the images on
//! disk and diffs them against the recorded rows, so it works on any
//! filesystem — including network mounts (NFS/SMB) where inotify never sees
//! remote changes — and on very large trees where inotify watch limits are
//! exhausted. The inotify watcher (see `ui::watcher`) is only a low-latency
//! optimization layered on top of this; it is never required for correctness.
//!
//! Diff rules, per folder:
//! - On disk, not in DB  -> insert as Phase-1 structure, queue for enrichment.
//! - In DB, not on disk  -> soft-mark `missing` (keep the row so tags/edits
//!   survive a temporary unmount, move, or delete).
//! - Missing row reappears on disk -> clear `missing`; if size or mtime changed,
//!   re-queue for enrichment.
//! - Full check: a known file with a new size or mtime is re-queued too.
//! - Move/rename (best effort) -> a new file whose content hash matches a
//!   missing row in the same folder re-points that row (preserving tags/edits)
//!   instead of creating a new row plus a missing row.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use crate::db::Library;
use crate::model::{Folder, IndexRow};
use crate::scan::{is_image, is_video};

/// A summary of what a reconciliation changed. `added` photo ids are the ones
/// that now need Phase 2 enrichment.
#[derive(Debug, Default)]
pub struct Report {
    pub added: Vec<i64>,
    pub missing: usize,
    pub reappeared: usize,
    /// Ids of photos with new file content. They need Phase 2 enrichment.
    pub updated: Vec<i64>,
    pub moved: usize,
    pub removed: usize,
}

impl Report {
    /// Whether anything changed.
    pub fn changed(&self) -> bool {
        !self.added.is_empty()
            || self.missing > 0
            || self.reappeared > 0
            || !self.updated.is_empty()
            || self.moved > 0
            || self.removed > 0
    }
}


/// The phase of the running reconciliation, for the job indicator.
pub mod progress {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};

    pub const IDLE: u8 = 0;
    pub const SNAPSHOT: u8 = 1;
    pub const WALK: u8 = 2;
    pub const CHECK: u8 = 3;
    pub const VANISHED: u8 = 4;
    pub const APPLY: u8 = 5;

    pub static PHASE: AtomicU8 = AtomicU8::new(IDLE);
    /// Directories read in the walk.
    pub static DIRS: AtomicU64 = AtomicU64::new(0);
    /// Image files found in the walk.
    pub static FILES: AtomicU64 = AtomicU64::new(0);
    /// Directories checked against the DB snapshot.
    pub static CHECKED_DIRS: AtomicU64 = AtomicU64::new(0);
    /// Total directories to check.
    pub static TOTAL_DIRS: AtomicU64 = AtomicU64::new(0);
    /// `stat()` calls made by this run (metadata and exists).
    pub static STATS: AtomicU64 = AtomicU64::new(0);

    /// Reset all counters at the start of a run.
    pub fn reset() {
        for c in [&DIRS, &FILES, &CHECKED_DIRS, &TOTAL_DIRS, &STATS] {
            c.store(0, Relaxed);
        }
        PHASE.store(SNAPSHOT, Relaxed);
    }

    pub(super) fn stat() {
        STATS.fetch_add(1, Relaxed);
    }

    /// A one-line text of the current phase and counts.
    pub fn text() -> Option<String> {
        let stats = STATS.load(Relaxed);
        let t = match PHASE.load(Relaxed) {
            SNAPSHOT => "reading the database".to_string(),
            WALK => format!(
                "walking: {} folders, {} images",
                DIRS.load(Relaxed),
                FILES.load(Relaxed)
            ),
            CHECK => format!(
                "checking folders {} / {}, {} file stats",
                CHECKED_DIRS.load(Relaxed),
                TOTAL_DIRS.load(Relaxed),
                stats
            ),
            VANISHED => format!("checking removed folders, {stats} file stats"),
            APPLY => "saving changes".to_string(),
            _ => return None,
        };
        Some(t)
    }
}

/// A batch of database changes computed by walking the disk with no DB lock
/// held. `Library::apply_reconcile_plan` writes the whole batch in one short
/// transaction, so a long library walk never starves the UI on the single
/// connection mutex.
#[derive(Default)]
pub struct ReconcilePlan {
    /// Directories that hold images: upsert a folder row for each.
    pub folder_upserts: Vec<Folder>,
    /// New image files to insert as Phase-1 structure rows.
    pub photo_inserts: Vec<PhotoInsert>,
    /// Ids of missing rows whose file is back at the same path.
    pub reappeared: Vec<i64>,
    /// Known rows whose file has a new size or mtime.
    pub changed: Vec<PhotoChange>,
    /// Missing rows re-pointed at a new path (a move/rename).
    pub moves: Vec<PhotoMove>,
    /// Ids of rows whose file is gone from disk: soft-mark missing.
    pub mark_missing: Vec<i64>,
    /// Folder row ids to delete (empty on disk, no image subfolders).
    pub folder_deletes: Vec<i64>,
    /// The new content of the `scan_dirs` table: (path, mtime in ns). `None`
    /// keeps the table as it is (the one-directory reconcile).
    pub scan_dirs: Option<Vec<(String, i64)>>,
}

/// A new image file to insert. `dir` is its parent directory path, used to
/// resolve the folder id inside the apply transaction.
pub struct PhotoInsert {
    pub is_video: bool,
    pub dir: String,
    pub path: String,
    pub filename: String,
    pub size: i64,
    pub mod_time: i64,
}

/// The new file data of a row with changed content.
pub struct PhotoChange {
    pub id: i64,
    pub size: i64,
    pub mod_time: i64,
}

/// A move/rename: re-point a missing row `id` at a new path under `new_dir`.
pub struct PhotoMove {
    pub id: i64,
    pub new_dir: String,
    pub new_path: String,
    pub new_name: String,
    pub mod_time: i64,
}

/// A read-only snapshot of the folder rows and the photo indexes of the
/// folders that the walk must check. The walk diffs against it in memory.
struct DbSnapshot {
    /// folder path -> folder id.
    folder_id_by_path: HashMap<String, i64>,
    /// folder id -> (photo path -> row). Only the folders that the plan reads
    /// have an entry.
    index_by_folder: HashMap<i64, HashMap<String, IndexRow>>,
}

impl DbSnapshot {
    /// Read the folder rows. Read the photo index only for the folder paths
    /// that `need` accepts. Each read takes the lock briefly.
    fn read(lib: &Library, videos: bool, need: impl Fn(&str) -> bool) -> DbSnapshot {
        let mut folder_id_by_path = HashMap::new();
        let mut ids = Vec::new();
        for f in lib.folders().unwrap_or_default() {
            if need(&f.path) {
                ids.push(f.id);
            }
            folder_id_by_path.insert(f.path, f.id);
        }
        let mut index_by_folder = lib.photo_index_for_folders(&ids).unwrap_or_default();
        if !videos {
            for index in index_by_folder.values_mut() {
                index.retain(|path, _| !is_video(path));
            }
        }
        for id in ids {
            index_by_folder.entry(id).or_default();
        }
        DbSnapshot {
            folder_id_by_path,
            index_by_folder,
        }
    }

    /// The photo index for a directory path, if the directory has a folder row.
    fn index_for(&self, dir: &str) -> Option<&HashMap<String, IndexRow>> {
        let id = self.folder_id_by_path.get(dir)?;
        self.index_by_folder.get(id)
    }
}

/// A directory with an mtime this close to the scan start can change again in
/// the same timestamp tick. The walk does not trust such an mtime.
const MTIME_SLACK_NS: i64 = 2_000_000_000;

/// The state of one recursive walk over all roots.
struct Walk<'a> {
    videos: bool,
    /// The `scan_dirs` rows from the last walk: path -> mtime in ns.
    known: &'a HashMap<String, i64>,
    /// Parent path -> child paths, built from `known`.
    children: HashMap<String, Vec<String>>,
    /// Read every directory. Ignore the stored mtimes.
    full: bool,
    /// An mtime at or after this value is too recent to trust.
    trust_before_ns: i64,
    cancel: &'a Arc<AtomicBool>,
    /// The directories that the walk read: dir -> image files in it.
    by_dir: HashMap<PathBuf, Vec<PathBuf>>,
    /// The directories that the walk did not read (mtime not changed).
    clean: std::collections::HashSet<String>,
    /// The new `scan_dirs` rows.
    seen: Vec<(String, i64)>,
}

impl<'a> Walk<'a> {
    fn new(known: &'a HashMap<String, i64>, full: bool, cancel: &'a Arc<AtomicBool>) -> Self {
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for path in known.keys() {
            if let Some(parent) = Path::new(path).parent() {
                children
                    .entry(parent.to_string_lossy().into_owned())
                    .or_default()
                    .push(path.clone());
            }
        }
        let now_ns = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        Walk {
            videos: false,
            known,
            children,
            full,
            trust_before_ns: now_ns - MTIME_SLACK_NS,
            cancel,
            by_dir: HashMap::new(),
            clean: Default::default(),
            seen: Vec::new(),
        }
    }

    /// Walk `dir` and its subdirectories. Read a directory only when its mtime
    /// changed since the last walk. Get the subdirectories of an unchanged
    /// directory from `known`. An add or a remove of a subdirectory changes
    /// the parent mtime, so that list is correct.
    fn walk(&mut self, dir: &Path) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        progress::stat();
        let meta = match std::fs::metadata(dir) {
            Ok(m) if m.is_dir() => m,
            _ => return,
        };
        let mtime = mtime_ns(&meta);
        let trusted = mtime > 0 && mtime < self.trust_before_ns;
        let dir_str = dir.to_string_lossy().into_owned();
        progress::DIRS.fetch_add(1, Ordering::Relaxed);

        let unchanged = !self.full && trusted && self.known.get(&dir_str) == Some(&mtime);
        if unchanged {
            let kids = self.children.get(&dir_str).cloned().unwrap_or_default();
            self.clean.insert(dir_str.clone());
            self.seen.push((dir_str, mtime));
            for kid in kids {
                self.walk(Path::new(&kid));
            }
            return;
        }

        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return, // unreadable: not live, not recorded
        };
        self.seen.push((dir_str, if trusted { mtime } else { -1 }));
        // Ensure the directory itself has an entry even if it holds no images,
        // so a now-empty folder is reconciled (its photos marked missing).
        self.by_dir.entry(dir.to_path_buf()).or_default();
        for entry in entries.flatten() {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let path = entry.path();
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() {
                self.walk(&path);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_image(name) || (self.videos && ft.is_file() && crate::scan::video_candidate(&path, name)) {
                    progress::FILES.fetch_add(1, Ordering::Relaxed);
                    self.by_dir.entry(dir.to_path_buf()).or_default().push(path);
                }
            }
        }
    }

    /// Whether the walk found `path` (read or unchanged).
    fn is_live(&self, path: &str) -> bool {
        self.clean.contains(path) || self.by_dir.contains_key(Path::new(path))
    }
}

/// Whether `path` is `root` or lies under it.
fn under_root(path: &str, root: &str) -> bool {
    path == root
        || (path.starts_with(root)
            && path[root.len()..].starts_with(std::path::MAIN_SEPARATOR))
}

/// Reconcile every library root against disk. Skips the directories whose
/// mtime did not change since the last walk.
pub fn reconcile_all(lib: &Library, cancel: &Arc<AtomicBool>) -> Report {
    reconcile_all_with(lib, cancel, false)
}

/// Reconcile every library root against disk. Walks each root recursively with
/// no DB lock held, builds a `ReconcilePlan` in memory, then applies the plan
/// in one short transaction. Stops promptly when `cancel` becomes true.
/// `full` reads every directory and ignores the stored mtimes.
pub fn reconcile_all_with(lib: &Library, cancel: &Arc<AtomicBool>, full: bool) -> Report {
    use std::time::Instant;
    let started = Instant::now();
    progress::reset();
    let roots = lib.library_folders().unwrap_or_default();
    let known = if full { HashMap::new() } else { lib.scan_dirs().unwrap_or_default() };
    log::info!(
        "reconcile: {} roots, {} known dirs, full = {full}",
        roots.len(),
        known.len()
    );

    // 1. Walk every root. No DB lock.
    progress::PHASE.store(progress::WALK, Ordering::Relaxed);
    let mut walk = Walk::new(&known, full, cancel);
    walk.videos = lib.discover_videos();
    for root in &roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let walk_start = Instant::now();
        let (d0, r0) = (progress::DIRS.load(Ordering::Relaxed), walk.by_dir.len());
        walk.walk(Path::new(&root.path));
        log::info!(
            "reconcile: root {} walked in {:.2?} ({} dirs, {} read)",
            root.path,
            walk_start.elapsed(),
            progress::DIRS.load(Ordering::Relaxed) - d0,
            walk.by_dir.len() - r0
        );
    }
    // A cancelled walk saw only part of the disk. Its plan can mark present
    // photos as missing. Stop now. A newer reconcile does the work.
    if cancel.load(Ordering::Relaxed) {
        progress::PHASE.store(progress::IDLE, Ordering::Relaxed);
        log::info!("reconcile: cancelled after {:.2?}.", started.elapsed());
        return Report::default();
    }

    // 2. Read the snapshot for the read directories and the vanished ones.
    progress::PHASE.store(progress::SNAPSHOT, Ordering::Relaxed);
    let snap_start = Instant::now();
    let root_paths: Vec<&str> = roots.iter().map(|r| r.path.as_str()).collect();
    let snapshot = DbSnapshot::read(lib, walk.videos, |p| {
        walk.by_dir.contains_key(Path::new(p))
            || (!walk.is_live(p) && root_paths.iter().any(|r| under_root(p, r)))
    });
    log::info!(
        "reconcile: snapshot read in {:.2?} ({} folders, {} indexed)",
        snap_start.elapsed(),
        snapshot.folder_id_by_path.len(),
        snapshot.index_by_folder.len()
    );

    // 3. Diff the read directories against the snapshot.
    let mut plan = ReconcilePlan::default();
    let mut report = Report::default();
    progress::PHASE.store(progress::CHECK, Ordering::Relaxed);
    progress::TOTAL_DIRS.store(walk.by_dir.len() as u64, Ordering::Relaxed);
    let check_start = Instant::now();
    for (dir, files) in &walk.by_dir {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        plan_dir(&snapshot, dir, files, full, &mut plan, &mut report);
        progress::CHECKED_DIRS.fetch_add(1, Ordering::Relaxed);
    }
    log::info!(
        "reconcile: checked {} dirs in {:.2?}",
        walk.by_dir.len(),
        check_start.elapsed()
    );

    // 4. Directories that once held photos but are gone: mark photos missing.
    progress::PHASE.store(progress::VANISHED, Ordering::Relaxed);
    plan_vanished_dirs(&snapshot, &root_paths, &walk, cancel, &mut plan, &mut report);
    if cancel.load(Ordering::Relaxed) {
        progress::PHASE.store(progress::IDLE, Ordering::Relaxed);
        return Report::default();
    }

    // 5. Apply the whole batch in one transaction. This is the only DB write.
    plan.scan_dirs = Some(std::mem::take(&mut walk.seen));
    progress::PHASE.store(progress::APPLY, Ordering::Relaxed);
    let apply_start = Instant::now();
    match lib.apply_reconcile_plan(&plan) {
        Ok(added) => report.added = added,
        Err(e) => log::warn!("reconcile: apply plan failed: {e}"),
    }
    progress::PHASE.store(progress::IDLE, Ordering::Relaxed);
    log::info!(
        "reconcile: plan applied in {:.2?} ({} folder upserts, {} inserts)",
        apply_start.elapsed(),
        plan.folder_upserts.len(),
        plan.photo_inserts.len()
    );
    log::info!(
        "reconcile: done in {:.2?} ({} added, {} missing, {} back, {} moved, {} removed)",
        started.elapsed(),
        report.added.len(),
        report.missing,
        report.reappeared,
        report.moved,
        report.removed
    );
    report
}

/// Plan the reconcile for a single directory against the snapshot. `files` is
/// the set of image paths currently on disk in `dir`. Pushes changes into
/// `plan` and counts them in `report`. Does no DB I/O.
fn plan_dir(
    snap: &DbSnapshot,
    dir: &Path,
    files: &[PathBuf],
    full: bool,
    plan: &mut ReconcilePlan,
    report: &mut Report,
) {
    let dir_str = dir.to_string_lossy().into_owned();

    // A directory with no images does not get a folder row unless it already
    // has one. Pure-container directories (only subfolders) stay out of the
    // `folders` table — they exist only as albums in the Library tree.
    let has_folder_row = snap.folder_id_by_path.contains_key(&dir_str);
    if files.is_empty() && !has_folder_row {
        return; // never had photos; nothing to reconcile
    }

    // The known rows for this directory, from the snapshot.
    let empty = HashMap::new();
    let index = snap.index_for(&dir_str).unwrap_or(&empty);
    let on_disk: std::collections::HashSet<String> =
        files.iter().map(|p| p.to_string_lossy().into_owned()).collect();

    // Move candidates, grouped by size: missing rows with a stored hash whose
    // path does not exist again.
    let mut missing_by_size: HashMap<i64, Vec<&IndexRow>> = HashMap::new();
    for (path, row) in index {
        if row.missing && !row.hash.is_empty() && !on_disk.contains(path) {
            missing_by_size.entry(row.size).or_default().push(row);
        }
    }

    // Count the changes in this directory. The folder row needs an upsert
    // only for a new folder or a folder with a change.
    let mut changes = 0usize;
    let mut new_files: Vec<(String, String, i64, i64)> = Vec::new();

    for path in files {
        let path_str = path.to_string_lossy().into_owned();
        match index.get(&path_str) {
            Some(row) => {
                if row.missing {
                    // A missing row's file is back at the same path.
                    plan.reappeared.push(row.id);
                    report.reappeared += 1;
                    changes += 1;
                } else if !full && !is_video(&path_str) {
                    // Present and known. Do not stat it. The walk found it.
                    continue;
                }
                progress::stat();
                let Ok(meta) = std::fs::metadata(path) else {
                    continue;
                };
                let (size, mod_time) = (meta.len() as i64, mtime_secs(&meta));
                if size != row.size || mod_time != row.mod_time {
                    plan.changed.push(PhotoChange { id: row.id, size, mod_time });
                    report.updated.push(row.id);
                    changes += 1;
                }
            }
            None => {
                // A new path. Only a new path needs the size and the mtime.
                progress::stat();
                let meta = match std::fs::metadata(path) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                new_files.push((path_str, name, meta.len() as i64, mtime_secs(&meta)));
            }
        }
    }

    for (path_str, name, size, mod_time) in new_files {
        changes += 1;
        // Try to treat it as a move of a missing row with the same content
        // (preserves tags/edits). Else insert fresh.
        if let Some(moved_id) = take_move_candidate(&mut missing_by_size, size, &path_str) {
            plan.moves.push(PhotoMove {
                id: moved_id,
                new_dir: dir_str.clone(),
                new_path: path_str,
                new_name: name,
                mod_time,
            });
            report.moved += 1;
        } else {
            plan.photo_inserts.push(PhotoInsert {
                is_video: is_video(&name),
                dir: dir_str.clone(),
                path: path_str,
                filename: name,
                size,
                mod_time,
            });
            // The id is assigned at apply time and added to the report there.
        }
    }

    // Rows whose file is gone from disk: soft-mark missing (unless already so).
    for (path, row) in index {
        if !row.missing && !on_disk.contains(path) {
            plan.mark_missing.push(row.id);
            report.missing += 1;
            changes += 1;
        }
    }

    // Upsert a folder row for a directory that holds images, when it is new
    // or changed. Moves and inserts need the row to resolve the folder id.
    if !files.is_empty() && (!has_folder_row || changes > 0) {
        progress::stat();
        if let Ok(meta) = std::fs::metadata(dir) {
            let mtime = mtime_secs(&meta);
            plan.folder_upserts.push(Folder {
                path: dir_str.clone(),
                name: dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                mtime,
                year: crate::scan::year_of(mtime),
                ..Default::default()
            });
        }
    }

    // If this directory holds no images on disk, has no photo rows and has no
    // image-containing subfolders, remove the folder row. Missing photos keep
    // the row; only an explicit cleanup removes them. A pure container
    // (subfolders that hold images) is NEVER removed — it stays as an album in
    // the Library tree.
    if files.is_empty() && index.is_empty() && !dir_has_images(dir) {
        if let Some(id) = snap.folder_id_by_path.get(&dir_str) {
            plan.folder_deletes.push(*id);
            report.removed += 1;
        }
    }
}

/// Whether `dir` contains any image anywhere beneath it (recursively). Used to
/// distinguish a truly empty folder (removable) from a container of subfolders
/// that hold images (kept as an album).
fn dir_has_images(dir: &Path) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return false,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => {
                if dir_has_images(&path) {
                    return true;
                }
            }
            Ok(ft) => {
                if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|name| is_image(name) || (ft.is_file() && crate::scan::video_candidate(&path, name)))
                    .unwrap_or(false)
                {
                    return true;
                }
            }
            Err(_) => {}
        }
    }
    false
}

/// Pop the id of the missing row with the content of the file at `path`, if
/// any. The size selects the candidates. The content hash confirms one.
fn take_move_candidate(
    missing_by_size: &mut HashMap<i64, Vec<&IndexRow>>,
    size: i64,
    path: &str,
) -> Option<i64> {
    if is_video(path) { return None; }
    let rows = missing_by_size.get_mut(&size)?;
    if rows.is_empty() {
        return None;
    }
    let hash = crate::scan::hash_file(Path::new(path)).ok()?;
    let i = rows.iter().position(|row| row.hash == hash)?;
    Some(rows.remove(i).id)
}

/// Plan missing-marks for recorded folders under a root whose directory the
/// walk did not find. Does no DB I/O. It reads only the snapshot.
fn plan_vanished_dirs(
    snap: &DbSnapshot,
    roots: &[&str],
    walk: &Walk,
    cancel: &Arc<AtomicBool>,
    plan: &mut ReconcilePlan,
    report: &mut Report,
) {
    for (path, fid) in &snap.folder_id_by_path {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if walk.is_live(path) || !roots.iter().any(|r| under_root(path, r)) {
            continue;
        }
        // Directory gone (or unreadable). Mark its non-missing photos missing.
        if let Some(index) = snap.index_by_folder.get(fid) {
            if !index.values().any(|row| !row.missing) {
                continue; // all rows already missing
            }
            // A directory that is gone needs no per-file stat. Stat each file
            // only when the directory still exists (for example, unreadable).
            progress::stat();
            let dir_exists = Path::new(path).exists();
            for (p, row) in index {
                if row.missing {
                    continue;
                }
                let gone = if dir_exists {
                    progress::stat();
                    !Path::new(p).exists()
                } else {
                    true
                };
                if gone {
                    plan.mark_missing.push(row.id);
                    report.missing += 1;
                }
            }
        }
    }
}

/// Modification time of a file/dir in nanoseconds since the Unix epoch.
fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Modification time of a file/dir as a Unix timestamp (seconds).
fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Reconcile a single directory (not recursive) against disk. Used by the
/// inotify fast-path to react to a change in one folder without walking the
/// whole tree. Returns the photo ids that now need enrichment.
pub fn reconcile_one_dir(lib: &Library, dir: &Path) -> Report {
    let videos = lib.discover_videos();
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            if is_file {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if is_image(name) || (videos && crate::scan::video_candidate(&path, name)) {
                        files.push(path);
                    }
                }
            }
        }
    }
    // Build a one-directory plan against a fresh snapshot, then apply it.
    let dir_key = dir.to_string_lossy().into_owned();
    let snapshot = DbSnapshot::read(lib, videos, |p| p == dir_key);
    let mut plan = ReconcilePlan::default();
    let mut report = Report::default();
    plan_dir(&snapshot, dir, &files, false, &mut plan, &mut report);
    if let Ok(added) = lib.apply_reconcile_plan(&plan) {
        report.added = added;
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png() -> &'static [u8] {
        &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ]
    }

    #[test]
    fn reconcile_detects_add_and_remove() {
        let base = std::env::temp_dir().join(format!("pichouse-recon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Image lives in a subfolder so the root acts as a container and the
        // subfolder as the image-holding leaf.
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("a.png"), tiny_png()).unwrap();

        let db_path = std::env::temp_dir().join(format!("pichouse-recon-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        let lib = Library::open_at(&db_path).unwrap();
        lib.add_library_folder(&base.to_string_lossy()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));

        // First reconcile: a.png is added. Only the leaf subfolder gets a folder
        // row; the container root does not (no phantom 0-image folder).
        let r = reconcile_all(&lib, &cancel);
        assert_eq!(r.added.len(), 1);
        assert_eq!(r.missing, 0);
        let folders = lib.folders().unwrap();
        assert_eq!(folders.len(), 1, "only the image-holding subfolder is a folder row");
        assert!(folders[0].path.ends_with("sub"));

        // Second reconcile: nothing changed.
        let r = reconcile_all(&lib, &cancel);
        assert!(!r.changed());

        // Remove the only image: the photo goes missing. The folder row stays
        // until the user clears the missing photo.
        std::fs::remove_file(sub.join("a.png")).unwrap();
        let r = reconcile_all(&lib, &cancel);
        assert_eq!((r.missing, r.removed), (1, 0));
        assert_eq!(lib.folders().unwrap().len(), 1);
        lib.delete_missing_photos().unwrap();
        let r = reconcile_all_with(&lib, &cancel, true);
        assert_eq!(r.removed, 1);
        assert!(lib.folders().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
    }

    #[test]
    fn reconcile_keeps_container_but_not_phantom_folder() {
        // A directory that holds only a subfolder-of-images must not become a
        // folder row; only the image-holding subfolder does.
        let base = std::env::temp_dir()
            .join(format!("pichouse-recon2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let container = base.join("Trips");
        let leaf = container.join("2020");
        std::fs::create_dir_all(&leaf).unwrap();
        std::fs::write(leaf.join("p.png"), tiny_png()).unwrap();

        let db_path = std::env::temp_dir()
            .join(format!("pichouse-recon2-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        let lib = Library::open_at(&db_path).unwrap();
        lib.add_library_folder(&base.to_string_lossy()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));

        reconcile_all(&lib, &cancel);
        let folders = lib.folders().unwrap();
        assert_eq!(folders.len(), 1, "only the leaf holding images is a folder");
        assert!(folders[0].path.ends_with("2020"));
        // Neither the container nor the root has a folder row.
        assert!(lib.folder_id_by_path(&container.to_string_lossy()).unwrap().is_none());
        assert!(lib.folder_id_by_path(&base.to_string_lossy()).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
    }

    fn png(path: &Path, w: u32, h: u32) {
        image::RgbaImage::from_pixel(w, h, image::Rgba([9, 8, 7, 255]))
            .save(path)
            .unwrap();
    }

    fn enrich(lib: &Library, id: i64) {
        let p = lib.photo_by_id(id).unwrap().unwrap();
        let (e, _) = crate::scan::enrich_file_with_image(Path::new(&p.path)).unwrap();
        lib.enrich_photo(id, e.taken_at, e.width, e.height, &e.hash, e.phash).unwrap();
    }

    fn exact_groups(lib: &Library) -> usize {
        let folders: Vec<i64> = lib.folders().unwrap().iter().map(|f| f.id).collect();
        let photos = lib.photos_in_folders(&folders).unwrap();
        crate::dedup::find_duplicates(&photos, 0, &Default::default(), &AtomicBool::new(false)).len()
    }

    #[test]
    fn changed_content_resets_hashes() {
        for missing_scan in [false, true] {
            let tmp = TempDir::new(&format!("changed{missing_scan}"));
            let dir = tmp.0.join("lib");
            std::fs::create_dir_all(&dir).unwrap();
            let (a, b) = (dir.join("a.png"), dir.join("b.png"));
            png(&a, 4, 4);
            png(&b, 4, 4);
            let lib = Library::open_at(tmp.0.join("library.db")).unwrap();
            lib.add_library_folder(&dir.to_string_lossy()).unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            for id in reconcile_all(&lib, &cancel).added {
                enrich(&lib, id);
            }
            assert_eq!(exact_groups(&lib), 1);
            let find = |name: &str| {
                let fid = lib.folders().unwrap()[0].id;
                let photos = lib.photos_in_folder(fid).unwrap();
                photos.into_iter().find(|p| p.filename == name).unwrap()
            };
            let before = find("b.png");

            if missing_scan {
                std::fs::remove_file(&b).unwrap();
                reconcile_all_with(&lib, &cancel, true);
            }
            png(&b, 40, 30);
            let r = reconcile_all_with(&lib, &cancel, true);
            assert_eq!(r.updated, vec![before.id]);
            let reset = find("b.png");
            assert_eq!((reset.hash.as_str(), reset.phash, reset.thumb_ready), ("", 0, false));
            assert_eq!(reset.scan_state, crate::model::PhotoScanState::Structured);
            assert_eq!(exact_groups(&lib), 0);

            enrich(&lib, before.id);
            let after = find("b.png");
            assert_eq!((after.width, after.height), (40, 30));
            assert_ne!(after.hash, before.hash);
            assert_eq!(exact_groups(&lib), 0);
        }
    }

    #[test]
    fn move_needs_the_same_content() {
        let tmp = TempDir::new("move");
        let dir = tmp.0.join("lib");
        std::fs::create_dir_all(&dir).unwrap();
        let (a, outside) = (dir.join("a.bmp"), tmp.0.join("a.bmp"));
        let bmp = |path: &Path, v: u8| {
            image::RgbImage::from_pixel(4, 4, image::Rgb([v, v, v])).save(path).unwrap();
        };
        bmp(&a, 1);
        bmp(&dir.join("other.bmp"), 2);
        let lib = Library::open_at(tmp.0.join("library.db")).unwrap();
        lib.add_library_folder(&dir.to_string_lossy()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        for id in reconcile_all(&lib, &cancel).added {
            enrich(&lib, id);
        }
        let row = |name: &str| {
            let fid = lib.folders().unwrap()[0].id;
            let photos = lib.photos_in_folder(fid).unwrap();
            photos.into_iter().find(|p| p.filename == name).unwrap()
        };
        let id = row("a.bmp").id;
        lib.add_photo_tags(id, &["keep".to_string()], crate::model::TagSource::User)
            .unwrap();
        lib.set_photo_edit(&crate::model::PhotoEdit {
            photo_id: id,
            brightness: 7,
            ..Default::default()
        })
        .unwrap();
        let check = |name: &str| {
            let p = row(name);
            assert_eq!((p.id, p.missing), (id, false));
            assert!(p.path.ends_with(name));
            assert_eq!(lib.photo_tags(id).unwrap().len(), 1);
            assert_eq!(lib.photo_edit(id).unwrap().brightness, 7);
        };
        let check_new = |name: &str| {
            let p = row(name);
            assert_ne!(p.id, id);
            assert!(lib.photo_tags(p.id).unwrap().is_empty());
            assert_eq!(lib.photo_edit(p.id).unwrap().brightness, 0);
        };
        let full = || reconcile_all_with(&lib, &cancel, true);

        // Different content with the same size.
        std::fs::rename(&a, &outside).unwrap();
        full();
        bmp(&dir.join("new.bmp"), 3);
        assert_eq!(full().moved, 0);
        check_new("new.bmp");
        assert!(row("a.bmp").missing);

        // The same content under a new name.
        std::fs::rename(&outside, dir.join("renamed.bmp")).unwrap();
        assert_eq!(full().moved, 1);
        check("renamed.bmp");

        // The file returns together with a copy.
        std::fs::rename(dir.join("renamed.bmp"), &outside).unwrap();
        full();
        std::fs::rename(&outside, dir.join("renamed.bmp")).unwrap();
        std::fs::copy(dir.join("renamed.bmp"), dir.join("copy.bmp")).unwrap();
        let r = full();
        assert_eq!((r.reappeared, r.moved), (1, 0));
        check("renamed.bmp");
        check_new("copy.bmp");
    }

    #[test]
    fn verified_move_takes_the_new_mtime() {
        let tmp = TempDir::new("movetime");
        let dir = tmp.0.join("lib");
        std::fs::create_dir_all(&dir).unwrap();
        let (a, outside) = (dir.join("a.png"), tmp.0.join("a.png"));
        png(&a, 4, 4);
        let lib = Library::open_at(tmp.0.join("library.db")).unwrap();
        lib.add_library_folder(&dir.to_string_lossy()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let id = reconcile_all(&lib, &cancel).added[0];
        enrich(&lib, id);
        let before = lib.photo_by_id(id).unwrap().unwrap();

        std::fs::rename(&a, &outside).unwrap();
        reconcile_all_with(&lib, &cancel, true);
        let renamed = dir.join("b.png");
        std::fs::rename(&outside, &renamed).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(100);
        std::fs::File::options()
            .write(true)
            .open(&renamed)
            .unwrap()
            .set_modified(later)
            .unwrap();

        assert_eq!(reconcile_all_with(&lib, &cancel, true).moved, 1);
        assert!(reconcile_all_with(&lib, &cancel, true).updated.is_empty());
        let after = lib.photo_by_id(id).unwrap().unwrap();
        assert!(after.path.ends_with("b.png"));
        assert!(after.mod_time > before.mod_time);
        assert_eq!((after.hash, after.phash), (before.hash, before.phash));
        assert_eq!(after.scan_state, crate::model::PhotoScanState::Done);
    }

    #[test]
    fn delete_keeps_a_changed_duplicate() {
        for full_check in [false, true] {
            let tmp = TempDir::new(&format!("dupchanged{full_check}"));
            let dir = tmp.0.join("lib");
            std::fs::create_dir_all(&dir).unwrap();
            png(&dir.join("a.png"), 4, 4);
            png(&dir.join("b.png"), 4, 4);
            let lib = Library::open_at(tmp.0.join("library.db")).unwrap();
            lib.add_library_folder(&dir.to_string_lossy()).unwrap();
            let cancel = Arc::new(AtomicBool::new(false));
            for id in reconcile_all(&lib, &cancel).added {
                enrich(&lib, id);
            }
            let fid = lib.folders().unwrap()[0].id;
            let photos = lib.photos_in_folders(&[fid]).unwrap();
            let groups =
                crate::dedup::find_duplicates(&photos, 0, &Default::default(), &cancel);
            let group = &groups[0];
            let victim = group.photos.iter().find(|p| p.id != group.keep_id).unwrap();
            lib.add_photo_tags(victim.id, &["keep".to_string()], crate::model::TagSource::User)
                .unwrap();
            lib.set_photo_edit(&crate::model::PhotoEdit {
                photo_id: victim.id,
                brightness: 7,
                ..Default::default()
            })
            .unwrap();

            png(Path::new(&victim.path), 40, 30);
            if full_check {
                assert_eq!(reconcile_all_with(&lib, &cancel, true).updated, vec![victim.id]);
            }
            let new_bytes = std::fs::read(&victim.path).unwrap();
            assert!(lib.delete_photo_hard(victim.id, &victim.path, &victim.hash).is_err());
            assert_eq!(std::fs::read(&victim.path).unwrap(), new_bytes);
            assert_eq!(lib.photo_tags(victim.id).unwrap().len(), 1);
            assert_eq!(lib.photo_edit(victim.id).unwrap().brightness, 7);
        }
    }

    #[test]
    fn emptied_folder_keeps_tags_and_edits() {
        let tmp = TempDir::new("emptied");
        let lib_dir = tmp.0.join("lib");
        let leaf = lib_dir.join("leaf");
        std::fs::create_dir_all(&leaf).unwrap();
        let photo = leaf.join("a.png");
        let outside = tmp.0.join("a.png");
        std::fs::write(&photo, tiny_png()).unwrap();

        let lib = Library::open_at(tmp.0.join("library.db")).unwrap();
        lib.add_library_folder(&lib_dir.to_string_lossy()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let id = reconcile_all(&lib, &cancel).added[0];
        lib.add_photo_tags(id, &["keep".to_string()], crate::model::TagSource::User).unwrap();
        lib.set_photo_edit(&crate::model::PhotoEdit {
            photo_id: id,
            brightness: 7,
            ..Default::default()
        })
        .unwrap();

        std::fs::rename(&photo, &outside).unwrap();
        reconcile_all_with(&lib, &cancel, true);
        reconcile_all_with(&lib, &cancel, true);
        assert_eq!(lib.photos_missing().unwrap()[0].id, id);

        std::fs::rename(&outside, &photo).unwrap();
        assert_eq!(reconcile_all_with(&lib, &cancel, true).reappeared, 1);
        let p = lib.photo_by_id(id).unwrap().unwrap();
        assert!(!p.missing);
        assert_eq!(lib.photo_tags(id).unwrap().len(), 1);
        assert_eq!(lib.photo_edit(id).unwrap().brightness, 7);
    }

    /// A temporary folder that is removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = std::env::temp_dir()
                .join(format!("pichouse-recon-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Set the mtime of `p` to one hour ago, so the walk trusts it.
    fn age(p: &Path) {
        let t = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::open(p).unwrap().set_modified(t).unwrap();
    }

    #[test]
    fn reconcile_skips_unchanged_dirs() {
        let base = std::env::temp_dir().join(format!("pichouse-recon3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("x.png"), tiny_png()).unwrap();
        std::fs::write(b.join("y.png"), tiny_png()).unwrap();
        for d in [&base, &a, &b] {
            age(d);
        }
        let db_path = std::env::temp_dir().join(format!("pichouse-recon3-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        let lib = Library::open_at(&db_path).unwrap();
        lib.add_library_folder(&base.to_string_lossy()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));

        assert_eq!(reconcile_all(&lib, &cancel).added.len(), 2);
        assert_eq!(lib.scan_dirs().unwrap().len(), 3);

        // A file in `b` with the old mtime put back: the walk does not read `b`.
        std::fs::write(b.join("z.png"), tiny_png()).unwrap();
        let old = lib.scan_dirs().unwrap()[&b.to_string_lossy().into_owned()];
        let t = UNIX_EPOCH + std::time::Duration::from_nanos(old as u64);
        std::fs::File::open(&b).unwrap().set_modified(t).unwrap();
        assert!(!reconcile_all(&lib, &cancel).changed(), "unchanged dir is skipped");
        // A full check reads it.
        assert_eq!(reconcile_all_with(&lib, &cancel, true).added.len(), 1);

        // A new subfolder in `a` changes the mtime of `a`. The walk finds it.
        for d in [&base, &a, &b] {
            age(d);
        }
        reconcile_all(&lib, &cancel);
        let c = a.join("c");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("w.png"), tiny_png()).unwrap();
        assert_eq!(reconcile_all(&lib, &cancel).added.len(), 1, "new subfolder found");

        // A removed folder changes the mtime of `base`. Its photos go missing.
        std::fs::remove_dir_all(&b).unwrap();
        assert_eq!(reconcile_all(&lib, &cancel).missing, 2, "vanished folder found");

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
    }
}
