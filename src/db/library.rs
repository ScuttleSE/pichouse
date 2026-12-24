//! `library.db` metadata database: folders, photos, settings, scan state.

use std::path::Path;
use std::sync::Mutex;
use rusqlite::{params, Connection, OptionalExtension};

use crate::model::{IndexRow, Folder, LibraryFolder, Photo, PhotoScanState, ScanStatus};

use super::Result;

const SCHEMA: &str = include_str!("schema.sql");

/// A handle to the `library.db` metadata database.
///
/// The connection is wrapped in a `Mutex`. This gives interior mutability and
/// serializes every access, which also serializes the multi-statement tag
/// writes and their FTS maintenance.
pub struct Library {
    pub(super) conn: Mutex<Connection>,
    /// A second, read-only connection to the same file. WAL mode lets this
    /// connection read while the writer connection commits, so UI reads do not
    /// block behind an in-flight scan write on the writer `Mutex`. Hot UI read
    /// paths take `read_lock()` instead of `lock()`.
    pub(super) read_conn: Mutex<Connection>,
    /// Short-lived cache for the two expensive sidebar aggregates
    /// (`folder_photo_counts` and `new_photos_count`). Startup and many actions
    /// reload two sidebars back to back; the cache lets the second reload reuse
    /// the first computation instead of re-scanning the whole `photos` table.
    /// Every write path that changes photo membership calls
    /// `invalidate_count_cache`.
    pub(super) count_cache: Mutex<CountCache>,
    pub(super) problem_changes: Mutex<Option<async_channel::Sender<()>>>,
}

/// Cached sidebar aggregates with a coarse validity flag. `folder_counts` and
/// The settings key for the time of the last "Clear New Files".
pub const NEW_FILES_CLEARED_KEY: &str = "newfiles.cleared_at";

/// `new_files` are computed lazily and cleared by `invalidate_count_cache`.
#[derive(Default)]
pub(super) struct CountCache {
    pub(super) folder_counts: Option<std::collections::HashMap<i64, i64>>,
    pub(super) new_files: Option<(i64, i64)>, // (max_age_secs, count)
}

/// Current Unix time in seconds.
pub(super) fn now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Library {
    /// Acquire the shared connection lock, logging when the wait is long.
    ///
    /// Every DB method funnels through here, so a stall waiting on the single
    /// `Mutex<Connection>` (the main source of multi-second UI freezes during a
    /// scan) is visible in the log instead of being invisible. A `debug!` line
    /// is emitted before waiting and a `warn!` when the wait exceeds ~200 ms,
    /// tagged with the caller so a hang points at the exact operation.
    #[track_caller]
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        let caller = std::panic::Location::caller();
        // Fast path: try to take the lock without blocking or logging.
        if let Ok(g) = self.conn.try_lock() {
            return g;
        }
        // The lock is held elsewhere; this call will block. Log before waiting
        // so a hang shows this "waiting" line with no matching "acquired".
        log::debug!("db lock: waiting for connection ({caller})");
        let t = std::time::Instant::now();
        let g = self.conn.lock().unwrap();
        let waited = t.elapsed();
        if waited.as_millis() >= 200 {
            log::warn!("db lock: waited {:.2?} ({caller})", waited);
        } else {
            log::debug!("db lock: acquired after {:.2?} ({caller})", waited);
        }
        g
    }

    /// Acquire the read-only connection lock. Hot UI read paths use this so a
    /// scan write on the writer connection does not stall the UI. WAL mode
    /// permits concurrent reads on a separate connection. The read connection
    /// has its own `Mutex`, so only other UI reads contend here, and those are
    /// short.
    #[track_caller]
    pub(super) fn read_lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        let caller = std::panic::Location::caller();
        if let Ok(g) = self.read_conn.try_lock() {
            return g;
        }
        log::debug!("db read lock: waiting ({caller})");
        let t = std::time::Instant::now();
        let g = self.read_conn.lock().unwrap();
        let waited = t.elapsed();
        if waited.as_millis() >= 200 {
            log::warn!("db read lock: waited {:.2?} ({caller})", waited);
        }
        g
    }
}

/// Add columns introduced after the first release to an existing `photos`
/// table, so a database created by an older build gains them without a rebuild.
/// Each `ALTER TABLE ... ADD COLUMN` is idempotent here because we first read
/// the existing column set.
fn migrate(conn: &Connection) -> Result<()> {
    // Check unchanged folders once. Enabling discovery also clears both caches.
    let tx = conn.unchecked_transaction()?;
    if tx.execute(
        "INSERT OR IGNORE INTO settings(key,value) VALUES(?1,'1')",
        [crate::prefs::KEY_VIDEO_FORMATS_V3],
    )? == 1 && tx.query_row(
        "SELECT COALESCE((SELECT value FROM settings WHERE key=?1),'1')='1'",
        [crate::prefs::KEY_DISCOVER_VIDEOS],
        |row| row.get::<_, bool>(0),
    )? {
        tx.execute_batch("DELETE FROM scan_dirs; DELETE FROM scan_state;")?;
    }
    tx.commit()?;
    let mut have: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(photos)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in rows {
            have.insert(name?);
        }
    }
    if !have.contains("media_type") {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch("ALTER TABLE photos ADD COLUMN media_type INTEGER NOT NULL DEFAULT 0;
            DELETE FROM scan_dirs;
            DELETE FROM scan_state;
            DROP TRIGGER IF EXISTS trg_photos_face_stats_ins;
            DROP TRIGGER IF EXISTS trg_photos_face_stats_del;
            DROP TRIGGER IF EXISTS trg_photos_face_stats_upd;")?;
        tx.commit()?;
    }
    if !have.contains("scan_state") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN scan_state INTEGER NOT NULL DEFAULT 0;",
        )?;
        // Existing rows already have their EXIF/dimensions/hash, so mark them
        // done rather than re-enriching the whole library.
        conn.execute_batch("UPDATE photos SET scan_state = 2 WHERE hash <> '';")?;
    }
    if !have.contains("missing") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN missing INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if !have.contains("added_at") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN added_at INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    // photos.face_status: per-photo face-scan state mirror. 0 = not scanned,
    // 1 = queued, 2 = done, 3 = error. The face_scan table holds the detail;
    // this column gives a cheap filter on the photos row.
    if !have.contains("face_status") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN face_status INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    // photos.style_face_status: per-photo stylised-face-scan state mirror. Same
    // meaning as face_status but for the anime/cartoon/furry face system.
    if !have.contains("style_face_status") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN style_face_status INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    // photos.skip_face_scan: 1 when the user marks the photo unimportant. A
    // skipped photo is excluded from every future face scan (human and
    // stylised).
    if !have.contains("skip_face_scan") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN skip_face_scan INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    // The "Do not scan" action is gone. It deleted the faces of the marked
    // photos. Clear the flag and the scan state, so the next face scan finds
    // the faces again. No code sets the flag now, so this runs one time only.
    // Each run reads the full photos table 3 times.
    let skip_cleared: bool = conn
        .query_row(
            "SELECT 1 FROM settings WHERE key = 'migrate.skip_face_scan_cleared'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !skip_cleared {
        conn.execute_batch(
            "DELETE FROM face_scan WHERE photo_id IN \
                 (SELECT id FROM photos WHERE skip_face_scan = 1); \
             DELETE FROM style_face_scan WHERE photo_id IN \
                 (SELECT id FROM photos WHERE skip_face_scan = 1); \
             UPDATE photos SET skip_face_scan = 0, face_status = 0, style_face_status = 0 \
                 WHERE skip_face_scan = 1; \
             INSERT OR REPLACE INTO settings(key, value) \
                 VALUES('migrate.skip_face_scan_cleared', '1');",
        )?;
    }
    // faces.ignored and style_faces.ignored: 1 when the user ignores the face.
    // An ignored face keeps its row, so the photo stays face-scanned. It has no
    // person, character, or cluster, and clustering leaves it out.
    for table in ["faces", "style_faces"] {
        let mut cols: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows {
                cols.insert(name?);
            }
        }
        if !cols.contains("ignored") {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN ignored INTEGER NOT NULL DEFAULT 0;"
            ))?;
        }
    }
    // photos.phash: 64-bit perceptual hash (dHash) for the duplicate finder,
    // stored as a signed INTEGER bit-cast from u64. 0 means not yet computed.
    // Existing rows are backfilled lazily on the first duplicate scan.
    if !have.contains("phash") {
        conn.execute_batch(
            "ALTER TABLE photos ADD COLUMN phash INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    // video_metadata.stash_phash: same bit-cast-u64 convention as photos.phash,
    // for the Stash metadata backfill's perceptual-hash tie-break.
    let mut have_vm: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(video_metadata)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in rows {
            have_vm.insert(name?);
        }
    }
    if !have_vm.contains("stash_phash") {
        conn.execute_batch(
            "ALTER TABLE video_metadata ADD COLUMN stash_phash INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    // stash_matches.confirmed: 1 once the user accepts a probabilistic
    // stashdb_api match in the review queue. See src/ui/stashjobs.rs.
    let mut have_sm: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(stash_matches)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for name in rows {
            have_sm.insert(name?);
        }
    }
    if !have_sm.contains("confirmed") {
        conn.execute_batch(
            "ALTER TABLE stash_matches ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    for column in ["fingerprint_duration_ms", "scene_duration_ms"] {
        if !have_sm.contains(column) {
            conn.execute_batch(&format!("ALTER TABLE stash_matches ADD COLUMN {column} INTEGER;"))?;
        }
    }
    if !have_sm.contains("provider") {
        conn.execute_batch("ALTER TABLE stash_matches ADD COLUMN provider INTEGER NOT NULL DEFAULT 0 CHECK(provider IN (0,1));")?;
    }
    // Preserve older StashDB history and pending ties when the primary keys change.
    if !conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('stash_lookups') WHERE name='provider')", [], |r| r.get::<_, bool>(0))? {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch("DROP TRIGGER IF EXISTS stash_clear_candidates;
            DROP TRIGGER IF EXISTS stash_lookup_matched;
            DROP TRIGGER IF EXISTS stash_lookup_changed;
            ALTER TABLE stash_candidates RENAME TO old_stash_candidates;
            ALTER TABLE stash_lookups RENAME TO old_stash_lookups;")?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch("INSERT INTO stash_lookups(photo_id,checked_at,result)
            SELECT photo_id,checked_at,result FROM old_stash_lookups;
            INSERT INTO stash_candidates(photo_id,source,matched_at,stash_scene_id,title,studio,release_date,
                performers,tags,distance,fingerprint_duration_ms,scene_duration_ms)
            SELECT c.photo_id,'stashdb_api',l.checked_at,c.stash_scene_id,c.title,c.studio,c.release_date,
                c.performers,c.tags,c.distance,c.fingerprint_duration_ms,c.scene_duration_ms
            FROM old_stash_candidates c JOIN old_stash_lookups l ON c.photo_id=l.photo_id;
            DROP TABLE old_stash_candidates;
            DROP TABLE old_stash_lookups;")?;
        tx.commit()?;
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_stash_candidate_scene ON stash_candidates(stash_scene_id,provider);
        CREATE TRIGGER IF NOT EXISTS stash_clear_candidates AFTER INSERT ON stash_matches
        BEGIN
            DELETE FROM stash_candidates WHERE photo_id=NEW.photo_id AND provider=NEW.provider;
        END;
        CREATE TRIGGER IF NOT EXISTS stash_lookup_matched AFTER INSERT ON stash_matches
        WHEN NEW.source IN ('stashdb_api','fansdb_api')
        BEGIN
            INSERT OR REPLACE INTO stash_lookups(photo_id,provider,checked_at,result)
            VALUES(NEW.photo_id,NEW.provider,NEW.matched_at,'Matched');
        END;")?;
    // albums.kind: face-recognition kind (0 inherit, 1 Photo, 2 Art).
    {
        let mut ac: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(albums)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows {
                ac.insert(name?);
            }
        }
        if !ac.contains("kind") {
            conn.execute_batch("ALTER TABLE albums ADD COLUMN kind INTEGER NOT NULL DEFAULT 0;")?;
        }
        if !ac.contains("squashed") {
            conn.execute_batch(
                "ALTER TABLE albums ADD COLUMN squashed INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
    }
    // library_folders.first_scan_done_at (freshness "new files" boundary).
    {
        let mut lf: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(library_folders)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows {
                lf.insert(name?);
            }
        }
        if !lf.contains("first_scan_done_at") {
            conn.execute_batch(
                "ALTER TABLE library_folders ADD COLUMN first_scan_done_at INTEGER NOT NULL DEFAULT 0;",
            )?;
            // Existing libraries already finished their first scan; stamp now so
            // their photos are not treated as new (nothing recorded before this
            // moment counts as new).
            conn.execute_batch(
                "UPDATE library_folders SET first_scan_done_at = strftime('%s','now') WHERE first_scan_done_at = 0;",
            )?;
        }
    }
    // person_groups.cover_face_id / character_groups.cover_face_id: a
    // representative face for the group's tile, chosen via "Set face as
    // thumbnail". Added after the tables' initial release.
    {
        let mut pg: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(person_groups)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows {
                pg.insert(name?);
            }
        }
        if !pg.contains("cover_face_id") {
            conn.execute_batch(
                "ALTER TABLE person_groups ADD COLUMN cover_face_id INTEGER;",
            )?;
        }
    }
    {
        let mut cg: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(character_groups)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows {
                cg.insert(name?);
            }
        }
        if !cg.contains("cover_face_id") {
            conn.execute_batch(
                "ALTER TABLE character_groups ADD COLUMN cover_face_id INTEGER;",
            )?;
        }
    }
    // virtual_album_rules.group_id: optional membership in a one-level rule
    // group (virtual_album_rule_groups). NULL = top-level rule. Added after
    // the rules table's initial release.
    {
        let mut vr: std::collections::HashSet<String> = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(virtual_album_rules)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            for name in rows {
                vr.insert(name?);
            }
        }
        if !vr.contains("group_id") {
            conn.execute_batch(
                "ALTER TABLE virtual_album_rules ADD COLUMN group_id INTEGER \
                 REFERENCES virtual_album_rule_groups(id) ON DELETE CASCADE;",
            )?;
        }
        // The column is now guaranteed to exist (freshly created by SCHEMA,
        // or just added above), so the index is safe to create here.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_var_group ON virtual_album_rules(group_id);",
        )?;
    }
    // idx_photos_scan_added (below) starts with scan_state, so it replaces
    // the single-column index.
    conn.execute_batch("DROP INDEX IF EXISTS idx_photos_scan_state;")?;
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_photos_added_at ON photos(added_at);",
    )?;
    // A partial index for the "Missing Files" count. It holds only the
    // missing rows, so the count does not read the full table.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_photos_missing ON photos(missing) WHERE missing = 1;",
    )?;
    // The face scan queries filter on scan_state and missing and sort by
    // added_at. This index gives the rows in order, so LIMIT stops early.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_photos_scan_added \
         ON photos(scan_state, missing, added_at);",
    )?;
    // Partial indexes for the ignored faces. The sidebar counts them on each
    // reload. The `ignored` column comes from migrate, so the index is here.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_faces_ignored ON faces(photo_id) WHERE ignored = 1;
         CREATE INDEX IF NOT EXISTS idx_style_faces_ignored ON style_faces(photo_id) WHERE ignored = 1;
         CREATE INDEX IF NOT EXISTS idx_style_faces_unnamed_photos
             ON style_faces(character_id, cluster_id, photo_id, ignored, created_at)
             WHERE character_id IS NULL AND cluster_id IS NOT NULL;",
    )?;
    // The composite indexes in SCHEMA replace these single-column indexes.
    conn.execute_batch(
        "DROP INDEX IF EXISTS idx_photos_folder;
         DROP INDEX IF EXISTS idx_faces_person;
         DROP INDEX IF EXISTS idx_faces_cluster;
         DROP INDEX IF EXISTS idx_style_faces_character;
         DROP INDEX IF EXISTS idx_style_faces_cluster;",
    )?;
    // New content at a known path makes the derived data stale. The trigger
    // covers every writer of size and mod_time. A move changes the path and
    // has a verified hash, so the trigger skips it.
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS photos_content_changed
         AFTER UPDATE OF size, mod_time ON photos
         WHEN (NEW.size <> OLD.size OR NEW.mod_time <> OLD.mod_time) AND NEW.hash = OLD.hash
              AND NEW.path = OLD.path
         BEGIN
             UPDATE photos SET hash = '', phash = 0, thumb_ready = 0, scan_state = 0
             WHERE id = NEW.id;
         END;",
    )?;
    conn.execute_batch("CREATE TRIGGER IF NOT EXISTS video_changed AFTER UPDATE OF size, mod_time ON photos
        WHEN NEW.media_type = 1 AND (NEW.size <> OLD.size OR NEW.mod_time <> OLD.mod_time)
        BEGIN
            DELETE FROM video_metadata WHERE photo_id = NEW.id;
            UPDATE photos SET width = 0, height = 0 WHERE id = NEW.id;
        END;
        CREATE TRIGGER IF NOT EXISTS stash_video_changed AFTER UPDATE OF size, mod_time ON photos
        WHEN OLD.media_type = 1 AND (NEW.size <> OLD.size OR NEW.mod_time <> OLD.mod_time)
        BEGIN
            DELETE FROM stash_matches WHERE photo_id = NEW.id;
        END;
        CREATE TRIGGER IF NOT EXISTS stash_lookup_changed AFTER UPDATE OF size, mod_time ON photos
        WHEN NEW.size <> OLD.size OR NEW.mod_time <> OLD.mod_time
        BEGIN
            DELETE FROM stash_lookups WHERE photo_id = NEW.id;
            DELETE FROM stash_candidates WHERE photo_id = NEW.id;
        END;
        -- Use the ID as the key. A media_type key can displace the filename index during Stash imports.
        CREATE INDEX IF NOT EXISTS idx_video_ids ON photos(id) WHERE media_type = 1;
        CREATE INDEX IF NOT EXISTS idx_video_filename_size ON photos(filename, size)
            WHERE media_type = 1 AND missing = 0;
        DROP INDEX IF EXISTS idx_photos_video;
        DROP INDEX IF EXISTS idx_photos_filename_size;
        CREATE INDEX IF NOT EXISTS idx_photos_pending_folder ON photos(folder_id)
            WHERE media_type = 0 AND scan_state <> 2 AND missing = 0;
        CREATE INDEX IF NOT EXISTS pending_video ON photos(id) WHERE media_type = 1 AND missing = 0 AND scan_state = 0;")?;
    let tx = conn.unchecked_transaction()?;
    if tx.execute("INSERT OR IGNORE INTO settings(key,value) VALUES('stash_lookups.v1','1')", [])? == 1 {
        tx.execute("INSERT OR IGNORE INTO stash_lookups(photo_id,checked_at,result)
            SELECT photo_id,matched_at,'Matched' FROM stash_matches WHERE source='stashdb_api'", [])?;
    }
    if tx.execute("INSERT OR IGNORE INTO settings(key,value) VALUES('media_problems.v1','1')", [])? == 1 {
        tx.execute("INSERT OR IGNORE INTO media_problems(photo_id,kind,level,detail)
            SELECT photo_id,?1,1,'Pichouse could not read the video metadata.' FROM video_metadata
            WHERE failed=1 AND photo_id IN (SELECT id FROM photos)", [super::problems::Problem::Metadata as i64])?;
    }
    tx.commit()?;
    migrate_face_stats(conn)?;
    migrate_unassigned_faces(conn)?;
    Ok(())
}

/// The setting key that marks the one-time fill of `folder_face_stats`.
const FACE_STATS_MARKER: &str = "face_stats.v1";

/// Fill `folder_face_stats` one time, then create the triggers that keep it
/// current. The sidebar reads the per-folder face-scan counts from this table.
/// A full count over all photos takes seconds on a large library.
///
/// A photo counts in `total` when `missing = 0`. It counts in `done` when it
/// also has `face_status = 2` or `style_face_status = 2`. These two columns
/// mirror `face_scan.state` and `style_face_scan.state`.
fn migrate_face_stats(conn: &Connection) -> Result<()> {
    let done: bool = conn
        .query_row(
            "SELECT 1 FROM settings WHERE key = ?1",
            params![FACE_STATS_MARKER],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !done {
        let t = std::time::Instant::now();
        log::info!("migrate: building folder_face_stats (one time)");
        // Drop old triggers first, so the bulk writes below do not fire them.
        conn.execute_batch(
            "BEGIN;
             DROP TRIGGER IF EXISTS trg_photos_face_stats_ins;
             DROP TRIGGER IF EXISTS trg_photos_face_stats_del;
             DROP TRIGGER IF EXISTS trg_photos_face_stats_upd;
             UPDATE photos SET face_status = \
                 COALESCE((SELECT state FROM face_scan WHERE photo_id = photos.id), 0) \
                 WHERE face_status IS NOT \
                 COALESCE((SELECT state FROM face_scan WHERE photo_id = photos.id), 0);
             UPDATE photos SET style_face_status = \
                 COALESCE((SELECT state FROM style_face_scan WHERE photo_id = photos.id), 0) \
                 WHERE style_face_status IS NOT \
                 COALESCE((SELECT state FROM style_face_scan WHERE photo_id = photos.id), 0);
             DELETE FROM folder_face_stats;
             INSERT INTO folder_face_stats(folder_id, total, done) \
                 SELECT folder_id, COUNT(*), \
                        SUM(CASE WHEN face_status = 2 OR style_face_status = 2 THEN 1 ELSE 0 END) \
                 FROM photos WHERE missing = 0 AND media_type = 0 GROUP BY folder_id;",
        )?;
        create_face_stats_triggers(conn)?;
        conn.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES(?1, '1')",
            params![FACE_STATS_MARKER],
        )?;
        conn.execute_batch("COMMIT;")?;
        log::info!("migrate: folder_face_stats built in {:.2?}", t.elapsed());
    } else {
        create_face_stats_triggers(conn)?;
    }
    Ok(())
}

/// Create the triggers that keep `folder_face_stats` current. Idempotent.
fn create_face_stats_triggers(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS trg_photos_face_stats_ins AFTER INSERT ON photos
         WHEN NEW.media_type = 0 AND NEW.missing = 0
         BEGIN
             INSERT INTO folder_face_stats(folder_id, total, done)
                 VALUES(NEW.folder_id, 1,
                        CASE WHEN NEW.face_status = 2 OR NEW.style_face_status = 2 THEN 1 ELSE 0 END)
                 ON CONFLICT(folder_id) DO UPDATE SET
                     total = total + 1,
                     done = done + excluded.done;
         END;
         CREATE TRIGGER IF NOT EXISTS trg_photos_face_stats_del AFTER DELETE ON photos
         WHEN OLD.media_type = 0 AND OLD.missing = 0
         BEGIN
             UPDATE folder_face_stats SET
                 total = total - 1,
                 done = done - (CASE WHEN OLD.face_status = 2 OR OLD.style_face_status = 2 THEN 1 ELSE 0 END)
                 WHERE folder_id = OLD.folder_id;
         END;
         CREATE TRIGGER IF NOT EXISTS trg_photos_face_stats_upd
         AFTER UPDATE OF folder_id, missing, face_status, style_face_status ON photos
         WHEN NEW.media_type = 0 AND (OLD.folder_id IS NOT NEW.folder_id
           OR OLD.missing IS NOT NEW.missing
           OR (OLD.face_status = 2 OR OLD.style_face_status = 2)
              IS NOT (NEW.face_status = 2 OR NEW.style_face_status = 2))
         BEGIN
             UPDATE folder_face_stats SET
                 total = total - 1,
                 done = done - (CASE WHEN OLD.face_status = 2 OR OLD.style_face_status = 2 THEN 1 ELSE 0 END)
                 WHERE folder_id = OLD.folder_id AND OLD.missing = 0;
             INSERT INTO folder_face_stats(folder_id, total, done)
                 SELECT NEW.folder_id, 1,
                        CASE WHEN NEW.face_status = 2 OR NEW.style_face_status = 2 THEN 1 ELSE 0 END
                 WHERE NEW.missing = 0
                 ON CONFLICT(folder_id) DO UPDATE SET
                     total = total + 1,
                     done = done + excluded.done;
         END;",
    )?;
    Ok(())
}

/// The SQL that fills `folder_unassigned_faces` from a full count.
const FILL_UNASSIGNED_SQL: &str = "DELETE FROM folder_unassigned_faces;
     INSERT INTO folder_unassigned_faces(folder_id, n)
         SELECT folder_id, COUNT(*) FROM (
             SELECT p.folder_id FROM faces f JOIN photos p ON p.id = f.photo_id
              WHERE f.person_id IS NULL AND f.ignored = 0 AND p.missing = 0
             UNION ALL
             SELECT p.folder_id FROM style_faces f JOIN photos p ON p.id = f.photo_id
              WHERE f.character_id IS NULL AND f.ignored = 0 AND p.missing = 0)
         GROUP BY folder_id;";

/// The setting key that marks the one-time fill of `folder_unassigned_faces`.
const UNASSIGNED_MARKER: &str = "unassigned_faces.v1";

/// Fill `folder_unassigned_faces` one time, then create the triggers that
/// keep it current.
///
/// `folder_unassigned_faces.n` is the number of faces in the folder with no
/// owner and `ignored = 0`, in photos with `missing = 0`. Real faces and
/// stylised faces both count. The sidebar reads this table on each reload.
/// A full count over all faces takes about 0.3 s on a large library.
fn migrate_unassigned_faces(conn: &Connection) -> Result<()> {
    let done: bool = conn
        .query_row(
            "SELECT 1 FROM settings WHERE key = ?1",
            params![UNASSIGNED_MARKER],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !done {
        let t = std::time::Instant::now();
        log::info!("migrate: building folder_unassigned_faces (one time)");
        conn.execute_batch(
            "BEGIN;
             DROP TRIGGER IF EXISTS trg_faces_unassigned_ins;
             DROP TRIGGER IF EXISTS trg_faces_unassigned_del;
             DROP TRIGGER IF EXISTS trg_faces_unassigned_upd;
             DROP TRIGGER IF EXISTS trg_style_faces_unassigned_ins;
             DROP TRIGGER IF EXISTS trg_style_faces_unassigned_del;
             DROP TRIGGER IF EXISTS trg_style_faces_unassigned_upd;
             DROP TRIGGER IF EXISTS trg_photos_unassigned_upd;
             DROP TRIGGER IF EXISTS trg_photos_unassigned_del;",
        )?;
        conn.execute_batch(FILL_UNASSIGNED_SQL)?;
        create_unassigned_triggers(conn)?;
        conn.execute(
            "INSERT OR REPLACE INTO settings(key, value) VALUES(?1, '1')",
            params![UNASSIGNED_MARKER],
        )?;
        conn.execute_batch("COMMIT;")?;
        log::info!("migrate: folder_unassigned_faces built in {:.2?}", t.elapsed());
    } else {
        create_unassigned_triggers(conn)?;
    }
    Ok(())
}

/// The trigger SQL for one face table. `tbl` is the table. `owner` is the
/// owner column. `pfx` is the trigger name prefix.
fn unassigned_face_triggers(tbl: &str, owner: &str, pfx: &str) -> String {
    format!(
        "CREATE TRIGGER IF NOT EXISTS {pfx}_ins AFTER INSERT ON {tbl}
         WHEN NEW.{owner} IS NULL AND NEW.ignored = 0
         BEGIN
             INSERT INTO folder_unassigned_faces(folder_id, n)
                 SELECT folder_id, 1 FROM photos WHERE id = NEW.photo_id AND missing = 0
                 ON CONFLICT(folder_id) DO UPDATE SET n = n + 1;
         END;
         CREATE TRIGGER IF NOT EXISTS {pfx}_del AFTER DELETE ON {tbl}
         WHEN OLD.{owner} IS NULL AND OLD.ignored = 0
         BEGIN
             UPDATE folder_unassigned_faces SET n = n - 1 WHERE folder_id =
                 (SELECT folder_id FROM photos WHERE id = OLD.photo_id AND missing = 0);
         END;
         CREATE TRIGGER IF NOT EXISTS {pfx}_upd
         AFTER UPDATE OF {owner}, ignored, photo_id ON {tbl}
         WHEN (OLD.{owner} IS NULL AND OLD.ignored = 0)
                IS NOT (NEW.{owner} IS NULL AND NEW.ignored = 0)
           OR OLD.photo_id IS NOT NEW.photo_id
         BEGIN
             UPDATE folder_unassigned_faces SET n = n - 1
                 WHERE OLD.{owner} IS NULL AND OLD.ignored = 0 AND folder_id =
                 (SELECT folder_id FROM photos WHERE id = OLD.photo_id AND missing = 0);
             INSERT INTO folder_unassigned_faces(folder_id, n)
                 SELECT folder_id, 1 FROM photos
                 WHERE id = NEW.photo_id AND missing = 0
                   AND NEW.{owner} IS NULL AND NEW.ignored = 0
                 ON CONFLICT(folder_id) DO UPDATE SET n = n + 1;
         END;"
    )
}

/// Create the triggers that keep `folder_unassigned_faces` current.
/// Idempotent.
fn create_unassigned_triggers(conn: &Connection) -> Result<()> {
    conn.execute_batch(&unassigned_face_triggers(
        "faces",
        "person_id",
        "trg_faces_unassigned",
    ))?;
    conn.execute_batch(&unassigned_face_triggers(
        "style_faces",
        "character_id",
        "trg_style_faces_unassigned",
    ))?;
    // A photo delete removes its faces first, while the photo row still
    // exists. So the face delete triggers find the folder. The foreign key
    // cascade then finds no faces.
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS trg_photos_unassigned_del BEFORE DELETE ON photos
         BEGIN
             DELETE FROM faces WHERE photo_id = OLD.id;
             DELETE FROM style_faces WHERE photo_id = OLD.id;
         END;
         CREATE TRIGGER IF NOT EXISTS trg_photos_unassigned_upd
         AFTER UPDATE OF folder_id, missing ON photos
         WHEN OLD.folder_id IS NOT NEW.folder_id OR OLD.missing IS NOT NEW.missing
         BEGIN
             UPDATE folder_unassigned_faces SET n = n -
                 ((SELECT COUNT(*) FROM faces WHERE photo_id = NEW.id
                     AND person_id IS NULL AND ignored = 0)
                  + (SELECT COUNT(*) FROM style_faces WHERE photo_id = NEW.id
                     AND character_id IS NULL AND ignored = 0))
                 WHERE folder_id = OLD.folder_id AND OLD.missing = 0;
             INSERT INTO folder_unassigned_faces(folder_id, n)
                 SELECT NEW.folder_id,
                        (SELECT COUNT(*) FROM faces WHERE photo_id = NEW.id
                            AND person_id IS NULL AND ignored = 0)
                        + (SELECT COUNT(*) FROM style_faces WHERE photo_id = NEW.id
                            AND character_id IS NULL AND ignored = 0)
                 WHERE NEW.missing = 0
                 ON CONFLICT(folder_id) DO UPDATE SET n = n + excluded.n;
         END;",
    )?;
    Ok(())
}

impl Library {
    /// Count the unassigned faces again from the face tables. Use it when the
    /// trigger-kept `folder_unassigned_faces` is out of sync.
    pub fn rebuild_unassigned_faces(&self) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch(&format!("BEGIN; {FILL_UNASSIGNED_SQL} COMMIT;"))?;
        Ok(())
    }

    /// Open (and initialize) `library.db` in the pichouse data directory.
    pub fn open() -> Result<Library> {
        let dir = super::config::data_dir()?;
        Library::open_at(dir.join("library.db"))
    }

    /// Open (and initialize) a library database at the given path.
    pub fn open_at<P: AsRef<Path>>(path: P) -> Result<Library> {
        let path = path.as_ref();
        let conn = Connection::open(path)?;
        // Writer connection PRAGMAs. WAL lets a separate reader read while this
        // connection commits. NORMAL sync is durable under WAL and cuts fsync
        // cost on a large import. busy_timeout is a safety net. A larger cache,
        // mmap, and memory temp store speed the bulk scan.
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-262144;
             PRAGMA temp_store=MEMORY;
             PRAGMA mmap_size=268435456;
             PRAGMA wal_autocheckpoint=2000;",
        )?;
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;

        // Read-only connection to the same file for hot UI reads.
        let read_conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        read_conn.execute_batch(
            "PRAGMA query_only=ON;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-262144;
             PRAGMA temp_store=MEMORY;
             PRAGMA mmap_size=268435456;",
        )?;

        Ok(Library {
            conn: Mutex::new(conn),
            read_conn: Mutex::new(read_conn),
            count_cache: Mutex::new(CountCache::default()),
            problem_changes: Mutex::new(None),
        })
    }

    /// Clear the sidebar aggregate cache. Call this after any write that changes
    /// which photos exist or which folder they belong to (scan insert,
    /// reconcile, delete, missing marks).
    pub fn invalidate_count_cache(&self) {
        let mut c = self.count_cache.lock().unwrap();
        c.folder_counts = None;
        c.new_files = None;
    }

    /// Truncate the write-ahead log back into the main database file. During a
    /// long import the UI read connection holds snapshots that stop the
    /// automatic passive checkpoint from resetting the WAL, so it grows without
    /// bound and every read pays a longer WAL scan. A periodic TRUNCATE
    /// checkpoint from the writer keeps the WAL small. It is best-effort: if a
    /// reader is mid-read the checkpoint does less work and returns, which is
    /// fine.
    pub fn checkpoint(&self) {
        let conn = self.lock();
        // Log the WAL size before/after so a growing WAL is visible in the log.
        let before: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                // Columns: busy, log (pages in WAL), checkpointed.
                r.get::<_, i64>(1)
            })
            .unwrap_or(-1);
        log::debug!("wal checkpoint(TRUNCATE): wal was {before} pages");
    }

    /// Record a user-added root folder. Idempotent.
    pub fn add_library_folder(&self, path: &str) -> Result<LibraryFolder> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO library_folders(path, added_at) VALUES(?1, ?2)
             ON CONFLICT(path) DO NOTHING",
            params![path, now()],
        )?;
        // A new or re-added root must get a full read. Old rows under it can
        // skip directories that have no folder rows yet.
        conn.execute("DELETE FROM scan_dirs", [])?;
        let lf = conn.query_row(
            "SELECT id, path, added_at, first_scan_done_at FROM library_folders WHERE path = ?1",
            params![path],
            |r| {
                Ok(LibraryFolder {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    added_at: r.get(2)?,
                    first_scan_done_at: r.get(3)?,
                })
            },
        )?;
        Ok(lf)
    }

    /// Delete a user-added root folder and all folders/photos scanned beneath it
    /// (matched by path prefix).
    pub fn remove_library_folder(&self, path: &str) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        // Not LIKE: it treats `_` and `%` as wildcards and ignores case.
        let prefix = descendant_prefix(path);
        tx.execute(
            "DELETE FROM folders WHERE path = ?1 OR instr(path, ?2) = 1",
            params![path, prefix],
        )?;
        tx.execute("DELETE FROM library_folders WHERE path = ?1", params![path])?;
        tx.execute("DELETE FROM scan_dirs", [])?;
        tx.commit()?;
        Ok(())
    }

    /// All user-added root folders.
    pub fn library_folders(&self) -> Result<Vec<LibraryFolder>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, added_at, first_scan_done_at FROM library_folders ORDER BY path",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(LibraryFolder {
                id: r.get(0)?,
                path: r.get(1)?,
                added_at: r.get(2)?,
                first_scan_done_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Mark a root's first full scan as complete (records the boundary after
    /// which added files count as "new"). No-op if already stamped, so a rescan
    /// does not move the boundary forward.
    pub fn mark_first_scan_done(&self, root_path: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE library_folders SET first_scan_done_at = ?1
             WHERE path = ?2 AND first_scan_done_at = 0",
            params![now(), root_path],
        )?;
        drop(conn);
        self.invalidate_count_cache();
        Ok(())
    }

    /// Whether a root's first full scan has completed (`first_scan_done_at` is
    /// stamped). The scan worker uses this to decide whether newly discovered
    /// folders are auto-filed into the disk-mirror album tree (first scan) or
    /// left unassigned for the "New folders" section (later scans). Unknown
    /// roots count as done, so a typo'd path cannot re-enable auto-filing.
    pub fn root_first_scan_done(&self, root_path: &str) -> Result<bool> {
        let conn = self.read_lock();
        let stamp: i64 = conn.query_row(
            "SELECT first_scan_done_at FROM library_folders WHERE path = ?1",
            params![root_path],
            |r| r.get(0),
        )?;
        Ok(stamp != 0)
    }

    /// Root folders whose first scan never completed but which already hold at
    /// least one recorded photo. These are the roots an interrupted initial scan
    /// left partial. The UI offers to resume them at startup. A root with a zero
    /// boundary and no photos is a freshly added, never-scanned folder, not an
    /// interrupted one, so it is excluded.
    pub fn interrupted_scan_roots(&self) -> Result<Vec<LibraryFolder>> {
        let sep = std::path::MAIN_SEPARATOR.to_string();
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT lf.id, lf.path, lf.added_at, lf.first_scan_done_at
             FROM library_folders lf
             WHERE lf.first_scan_done_at = 0
               AND EXISTS (
                   SELECT 1 FROM photos p JOIN folders f ON f.id = p.folder_id
                   WHERE f.path = lf.path OR f.path LIKE lf.path || ?1 || '%'
               )
             ORDER BY lf.path",
        )?;
        let rows = stmt.query_map(params![sep], |r| {
            Ok(LibraryFolder {
                id: r.get(0)?,
                path: r.get(1)?,
                added_at: r.get(2)?,
                first_scan_done_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Insert or update a scanned folder and return its id.
    pub fn upsert_folder(&self, f: &Folder) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO folders(path, name, mtime, year) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET name=excluded.name, mtime=excluded.mtime, year=excluded.year",
            params![f.path, f.name, f.mtime, f.year],
        )?;
        let id =
            conn.query_row("SELECT id FROM folders WHERE path = ?1", params![f.path], |r| {
                r.get(0)
            })?;
        Ok(id)
    }

    /// The id of a scanned folder by path, without creating it. `None` if no
    /// such folder row exists.
    pub fn folder_id_by_path(&self, path: &str) -> Result<Option<i64>> {
        let conn = self.lock();
        let id: Option<i64> = conn
            .query_row("SELECT id FROM folders WHERE path = ?1", params![path], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(id)
    }

    /// Resume-cursor lookup for the scanner. Returns `(stored_mtime, is_done)`
    /// for a directory by path, joining the `folders` row with its `scan_state`.
    /// `None` when the directory was never scanned. The scanner skips a
    /// re-walk of a directory that is `Done` and whose stored mtime still
    /// matches the directory on disk, which turns an interrupted first scan into
    /// a fast skip over the folders it already recorded.
    pub fn folder_scan_cursor(&self, path: &str) -> Result<Option<(i64, bool)>> {
        let conn = self.read_lock();
        let row: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT f.mtime, s.status
                 FROM folders f LEFT JOIN scan_state s ON s.folder_id = f.id
                 WHERE f.path = ?1",
                params![path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(mtime, status)| (mtime, status.as_deref() == Some("done"))))
    }

    /// Delete a scanned folder row (and, by cascade, its photos and album
    /// membership). Used to drop a folder that no longer holds any images.
    pub fn delete_folder(&self, folder_id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM folders WHERE id = ?1", params![folder_id])?;
        Ok(())
    }

    /// Count photos currently marked missing (soft-deleted from disk).
    pub fn missing_photo_count(&self) -> Result<i64> {
        let conn = self.read_lock();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM photos WHERE missing = 1", [], |r| {
            r.get(0)
        })?;
        Ok(n)
    }

    /// Hard-delete all photo rows marked missing. Their tags and virtual-album
    /// memberships are removed by ON DELETE CASCADE. Returns the number of rows
    /// deleted.
    pub fn delete_missing_photos(&self) -> Result<usize> {
        let conn = self.lock();
        let n = conn.execute("DELETE FROM photos WHERE missing = 1", [])?;
        drop(conn);
        self.invalidate_count_cache();
        Ok(n)
    }

    /// All photos currently marked missing (soft-deleted from disk), grouped by
    /// folder then filename.
    pub fn photos_missing(&self) -> Result<Vec<Photo>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id, folder_id, path, filename, size, mod_time, taken_at, width, height, hash, thumb_ready, orientation, ai_status, scan_state, missing, added_at, phash, skip_face_scan, media_type
             FROM photos WHERE missing = 1 ORDER BY folder_id ASC, filename ASC",
        )?;
        let rows = stmt.query_map([], map_photo)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// All scanned folders ordered by year (desc) then name.
    pub fn folders(&self) -> Result<Vec<Folder>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id, path, name, mtime, year FROM folders ORDER BY year DESC, name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Folder {
                id: r.get(0)?,
                path: r.get(1)?,
                name: r.get(2)?,
                mtime: r.get(3)?,
                year: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// A cheap change-signature for the sidebar: the folder count and the album
    /// count. During a scan the sidebar compares this against the last reload
    /// and skips the whole rebuild when neither grew, so an idle refresh tick
    /// does no `TreeData` or tree-model work. Both queries are `COUNT(*)` on the
    /// read connection, so they do not block on the scan writer.
    pub fn tree_signature(&self) -> Result<(i64, i64)> {
        let conn = self.read_lock();
        let folders: i64 = conn.query_row("SELECT COUNT(*) FROM folders", [], |r| r.get(0))?;
        let albums: i64 = conn.query_row("SELECT COUNT(*) FROM albums", [], |r| r.get(0))?;
        Ok((folders, albums))
    }

    /// Load a single folder by id.
    pub fn folder_by_id(&self, id: i64) -> Result<Option<Folder>> {
        let conn = self.read_lock();
        let f = conn
            .query_row(
                "SELECT id, path, name, mtime, year FROM folders WHERE id = ?1",
                params![id],
                |r| {
                    Ok(Folder {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        name: r.get(2)?,
                        mtime: r.get(3)?,
                        year: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(f)
    }

    /// A map of folder id to its photo count.
    pub fn folder_photo_counts(&self) -> Result<std::collections::HashMap<i64, i64>> {        if let Some(c) = self.count_cache.lock().unwrap().folder_counts.clone() {
            return Ok(c);
        }
        let conn = self.read_lock();
        let mut out = std::collections::HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT folder_id, COUNT(*) FROM photos GROUP BY folder_id")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (fid, n) = row?;
                out.insert(fid, n);
            }
        }
        drop(conn);
        self.count_cache.lock().unwrap().folder_counts = Some(out.clone());
        Ok(out)
    }

    /// Insert or update a photo by path and return its id. Does not modify an
    /// existing photo's `orientation` or `ai_status`. Sets `scan_state` from the
    /// photo (a fully populated photo should pass `PhotoScanState::Done`).
    #[allow(dead_code)] // Kept API for single-photo upsert.
    pub fn upsert_photo(&self, p: &Photo) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO photos(folder_id, path, filename, size, mod_time, taken_at, width, height, hash, thumb_ready, orientation, scan_state, missing, added_at, media_type)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, 0, ?12, ?13)
             ON CONFLICT(path) DO UPDATE SET
               folder_id=excluded.folder_id, filename=excluded.filename, size=excluded.size,
               mod_time=excluded.mod_time, taken_at=excluded.taken_at, width=excluded.width,
               height=excluded.height, hash=excluded.hash, scan_state=excluded.scan_state,
               missing=0",
            params![
                p.folder_id, p.path, p.filename, p.size, p.mod_time, p.taken_at,
                p.width, p.height, p.hash, p.thumb_ready as i64, p.scan_state.as_i64(), now(), p.is_video
            ],
        )?;
        let id =
            conn.query_row("SELECT id FROM photos WHERE path = ?1", params![p.path], |r| {
                r.get(0)
            })?;
        Ok(id)
    }

    /// Phase 1 insert: record only cheap stat data (path, filename, folder_id,
    /// size, mod_time) and return the photo id. EXIF, dimensions, and hash are
    /// left empty for the Phase 2 enrichment worker. Never clobbers an existing
    /// row's enriched fields (hash/dimensions/taken_at/scan_state), so a rescan
    /// preserves prior enrichment; it only clears the `missing` flag and updates
    /// size/mod_time.
    pub fn upsert_photo_structure(&self, p: &Photo) -> Result<i64> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO photos(folder_id, path, filename, size, mod_time, scan_state, missing, added_at, media_type)
             VALUES(?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
               folder_id=excluded.folder_id, filename=excluded.filename,
               size=excluded.size, mod_time=excluded.mod_time, missing=0",
            params![p.folder_id, p.path, p.filename, p.size, p.mod_time, now(), p.is_video],
        )?;
        let id =
            conn.query_row("SELECT id FROM photos WHERE path = ?1", params![p.path], |r| {
                r.get(0)
            })?;
        drop(conn);
        self.invalidate_count_cache();
        Ok(id)
    }

    /// Apply a whole reconcile plan in one short transaction. The disk walk
    /// runs with no DB lock and builds the plan in memory. This method takes
    /// the lock once, so a long library walk never starves the UI on the
    /// single connection mutex. Returns the new photo ids that need Phase 2
    /// enrichment (fresh inserts plus moved rows).
    pub fn apply_reconcile_plan(
        &self,
        plan: &crate::reconcile::ReconcilePlan,
    ) -> Result<Vec<i64>> {
        let ts = now();
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let mut added: Vec<i64> = Vec::new();
        {
            // 1. Upsert folders for directories that hold images. Build a
            //    path -> id map so photo inserts can resolve their folder id.
            let mut folder_ids: std::collections::HashMap<String, i64> =
                std::collections::HashMap::new();
            for f in &plan.folder_upserts {
                tx.execute(
                    "INSERT INTO folders(path, name, mtime, year) VALUES(?1, ?2, ?3, ?4)
                     ON CONFLICT(path) DO UPDATE SET name=excluded.name, mtime=excluded.mtime, year=excluded.year",
                    params![f.path, f.name, f.mtime, f.year],
                )?;
                let id: i64 = tx.query_row(
                    "SELECT id FROM folders WHERE path = ?1",
                    params![f.path],
                    |r| r.get(0),
                )?;
                folder_ids.insert(f.path.clone(), id);
            }

            // 2. Reappeared: a missing row's file is back at the same path.
            for id in &plan.reappeared {
                tx.execute(
                    "UPDATE photos SET missing = 0 WHERE id = ?1",
                    params![id],
                )?;
            }

            // Changed files: the photos_content_changed trigger resets the
            // hashes and the enrichment state.
            for c in &plan.changed {
                tx.execute(
                    "UPDATE photos SET size = ?1, mod_time = ?2 WHERE id = ?3",
                    params![c.size, c.mod_time, c.id],
                )?;
            }

            // 3. Moves: re-point a missing row at a new path (keeps tags/edits).
            for m in &plan.moves {
                let Some(fid) = folder_ids.get(&m.new_dir) else {
                    continue; // folder upsert failed; skip
                };
                tx.execute(
                    "UPDATE photos SET folder_id = ?1, path = ?2, filename = ?3, mod_time = ?4,
                     missing = 0 WHERE id = ?5",
                    params![fid, m.new_path, m.new_name, m.mod_time, m.id],
                )?;
                added.push(m.id);
            }

            // 4. New photos: insert a Phase-1 structure row, collect its id.
            {
                let mut ins = tx.prepare(
                    "INSERT INTO photos(folder_id, path, filename, size, mod_time, scan_state, missing, added_at, media_type)
                     VALUES(?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?7)
                     ON CONFLICT(path) DO UPDATE SET
                       folder_id=excluded.folder_id, filename=excluded.filename,
                       size=excluded.size, mod_time=excluded.mod_time, missing=0",
                )?;
                let mut sel = tx.prepare("SELECT id FROM photos WHERE path = ?1")?;
                for p in &plan.photo_inserts {
                    let Some(fid) = folder_ids.get(&p.dir) else {
                        continue; // folder upsert failed; skip
                    };
                    ins.execute(params![fid, p.path, p.filename, p.size, p.mod_time, ts, p.is_video])?;
                    let id: i64 = sel.query_row(params![p.path], |r| r.get(0))?;
                    added.push(id);
                }
            }

            // 5. Missing: soft-mark rows whose file is gone from disk.
            for id in &plan.mark_missing {
                tx.execute(
                    "UPDATE photos SET missing = 1 WHERE id = ?1",
                    params![id],
                )?;
            }

            // 6. Delete folder rows that hold no images and have no image
            //    subfolders. A folder with photo rows stays: the cascade would
            //    delete the tags and edits of missing photos.
            for id in &plan.folder_deletes {
                tx.execute(
                    "DELETE FROM folders WHERE id = ?1
                     AND NOT EXISTS (SELECT 1 FROM photos WHERE folder_id = ?1)",
                    params![id],
                )?;
            }

            // 7. Replace the walked-directory table, when the plan has one.
            if let Some(dirs) = &plan.scan_dirs {
                tx.execute("DELETE FROM scan_dirs", [])?;
                let mut ins =
                    tx.prepare("INSERT OR REPLACE INTO scan_dirs(path, mtime_ns) VALUES(?1, ?2)")?;
                for (path, mtime_ns) in dirs {
                    ins.execute(params![path, mtime_ns])?;
                }
            }
        }
        tx.commit()?;
        self.invalidate_count_cache();
        Ok(added)
    }

    /// Record a whole directory's photos in one transaction (Phase 1). Far
    /// cheaper than `upsert_photo_structure` per file: it takes the DB lock once
    /// for the batch instead of twice per photo, which speeds up the scan and,
    /// crucially, leaves the lock free between batches so the Phase 2 enrichment
    /// workers (and the UI) are not starved during a large scan. Does not return
    /// ids.
    pub fn insert_structure_batch(&self, photos: &[Photo]) -> Result<()> {
        if photos.is_empty() {
            return Ok(());
        }
        let ts = now();
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO photos(folder_id, path, filename, size, mod_time, scan_state, missing, added_at, media_type)
                 VALUES(?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?7)
                 ON CONFLICT(path) DO UPDATE SET
                   folder_id=excluded.folder_id, filename=excluded.filename,
                   size=excluded.size, mod_time=excluded.mod_time, missing=0",
            )?;
            for p in photos {
                stmt.execute(params![p.folder_id, p.path, p.filename, p.size, p.mod_time, ts, p.is_video])?;
            }
        }
        tx.commit()?;
        self.invalidate_count_cache();
        Ok(())
    }

    /// Ids of photos still needing Phase 2 enrichment (structured, not missing).
    /// Pass `Some(folder_id)` to limit to one folder, `None` for the whole
    /// library. Ordered by folder then filename for a stable worklist.
    /// Reset the Phase 2 enrichment state for every non-missing photo in a
    /// folder and return their ids. Backs the "Rescan all thumbnails" folder
    /// action: it forces a re-hash and thumbnail rebuild for the whole folder,
    /// not only the photos still marked unenriched. Sets `scan_state` back to 0
    /// so the enrichment worker picks them up again.
    pub fn reset_folder_enrichment(&self, folder_id: i64) -> Result<Vec<i64>> {
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET scan_state = 0 WHERE media_type = 0 AND folder_id = ?1 AND missing = 0",
            params![folder_id],
        )?;
        let mut out = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id FROM photos WHERE media_type = 0 AND folder_id = ?1 AND missing = 0 ORDER BY filename ASC",
            )?;
            let rows = stmt.query_map(params![folder_id], |r| r.get::<_, i64>(0))?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn photos_needing_enrichment(&self, folder_id: Option<i64>) -> Result<Vec<i64>> {
        let conn = self.lock();
        let mut out = Vec::new();
        match folder_id {
            Some(fid) => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM photos WHERE media_type = 0 AND scan_state <> 2 AND missing = 0 AND folder_id = ?1
                     ORDER BY filename ASC",
                )?;
                let rows = stmt.query_map(params![fid], |r| r.get::<_, i64>(0))?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id FROM photos WHERE media_type = 0 AND scan_state <> 2 AND missing = 0
                     ORDER BY folder_id ASC, filename ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Report whether a folder has a photo that still needs Phase 2
    /// enrichment. It stops at the first match and loads no id list.
    pub fn folder_needs_enrichment(&self, folder_id: i64) -> Result<bool> {
        let conn = self.read_lock();
        let b: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM photos \
             WHERE media_type = 0 AND folder_id = ?1 AND scan_state <> 2 AND missing = 0)",
            params![folder_id],
            |r| r.get(0),
        )?;
        Ok(b)
    }

    /// Count pending photos without sorting or loading their IDs.
    pub fn pending_enrichment_count_under(&self, root_path: &str) -> Result<usize> {
        let prefix = format!("{}{}%", root_path, std::path::MAIN_SEPARATOR);
        Ok(self.read_lock().query_row(
            "SELECT COUNT(*) FROM folders f CROSS JOIN photos p ON p.folder_id = f.id
             WHERE (f.path = ?1 OR f.path LIKE ?2)
               AND p.media_type = 0 AND p.scan_state <> 2 AND p.missing = 0",
            params![root_path, prefix],
            |r| r.get(0),
        )?)
    }

    /// Return the IDs of pending photos under one library root.
    pub fn photos_needing_enrichment_under(&self, root_path: &str) -> Result<Vec<i64>> {
        let conn = self.lock();
        let prefix = format!("{}{}%", root_path, std::path::MAIN_SEPARATOR);
        let mut stmt = conn.prepare(
            "SELECT p.id FROM folders f CROSS JOIN photos p ON f.id = p.folder_id
             WHERE p.media_type = 0 AND p.scan_state <> 2 AND p.missing = 0 AND (f.path = ?1 OR f.path LIKE ?2)
             ORDER BY f.path ASC, p.filename ASC",
        )?;
        let rows = stmt.query_map(params![root_path, prefix], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Stop at the first pending photo while a face scan waits for thumbnails.
    pub fn any_pending_enrichment_in(&self, folder_ids: &[i64]) -> Result<bool> {
        if folder_ids.is_empty() {
            return Ok(false);
        }
        let placeholders = vec!["?"; folder_ids.len()].join(",");
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM photos WHERE media_type = 0 AND scan_state <> 2
             AND missing = 0 AND folder_id IN ({placeholders}))"
        );
        Ok(self.read_lock().query_row(&sql, rusqlite::params_from_iter(folder_ids), |r| r.get(0))?)
    }

    /// Ids of photos still needing Phase 2 enrichment, scoped to a folder set.
    /// An empty folder set returns an empty list. Backs face-scan actions that
    /// must enrich a scan's target photos (and so generate their thumbnails)
    /// before detecting faces in them.
    pub fn photos_needing_enrichment_in(&self, folder_ids: &[i64]) -> Result<Vec<i64>> {
        if folder_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let placeholders = folder_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT id FROM photos WHERE media_type = 0 AND scan_state <> 2 AND missing = 0 AND folder_id IN ({placeholders})
             ORDER BY folder_id ASC, filename ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let ps: Vec<&dyn rusqlite::ToSql> = folder_ids
            .iter()
            .map(|f| f as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(ps.as_slice(), |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Record the Phase 2 enrichment result for a photo: EXIF taken date,
    /// pixel dimensions, and content hash, and mark it done.
    pub fn enrich_photo(
        &self,
        id: i64,
        taken_at: i64,
        width: i32,
        height: i32,
        hash: &str,
        phash: u64,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET taken_at = ?1, width = ?2, height = ?3, hash = ?4, phash = ?5, scan_state = 2
             WHERE id = ?6",
            params![taken_at, width, height, hash, phash as i64, id],
        )?;
        Ok(())
    }

    /// Set a photo's two-phase import state.
    pub fn set_photo_scan_state(&self, id: i64, state: PhotoScanState) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET scan_state = ?1 WHERE id = ?2",
            params![state.as_i64(), id],
        )?;
        Ok(())
    }

    /// Mark a photo missing (file gone from disk) or present again. The row and
    /// its tags/edits are kept regardless.
    pub fn set_photo_missing(&self, id: i64, missing: bool) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET missing = ?1 WHERE id = ?2",
            params![missing as i64, id],
        )?;
        Ok(())
    }

    /// Set a folder's year (refined from the earliest enriched `taken_at`).
    pub fn set_folder_year(&self, folder_id: i64, year: i32) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE folders SET year = ?1 WHERE id = ?2",
            params![year, folder_id],
        )?;
        Ok(())
    }

    /// The earliest known EXIF taken date among a folder's enriched photos, if
    /// any (ignores the `0` "unknown" sentinel).
    pub fn earliest_taken_at(&self, folder_id: i64) -> Result<Option<i64>> {
        let conn = self.read_lock();
        let v: Option<i64> = conn.query_row(
            "SELECT MIN(taken_at) FROM photos WHERE folder_id = ?1 AND taken_at > 0",
            params![folder_id],
            |r| r.get(0),
        )?;
        Ok(v)
    }

    /// "New files" grouped by folder: photos added to the library after their
    /// owning root's first scan completed, within the last `max_age_secs`, and
    /// still present on disk. Returned as `(Folder, photos)` pairs, folders
    /// ordered by their most-recent addition first, photos newest first.
    pub fn new_photos_grouped(
        &self,
        max_age_secs: i64,
    ) -> Result<Vec<(Folder, Vec<Photo>)>> {
        // Per-root boundary: a photo is new only if added after the root that
        // owns it finished its first scan. Roots are matched by path prefix.
        let roots = self.library_folders()?;
        let age_threshold = self.new_files_threshold(max_age_secs);

        let conn = self.read_lock();
        // Candidate photos: recent, not missing. Join the folder for its path.
        let mut stmt = conn.prepare(
            "SELECT p.id, p.folder_id, p.path, p.filename, p.size, p.mod_time, p.taken_at,
                    p.width, p.height, p.hash, p.thumb_ready, p.orientation, p.ai_status,
                    p.scan_state, p.missing, p.added_at, p.phash, p.skip_face_scan, p.media_type,
                    f.id, f.path, f.name, f.mtime, f.year
             FROM photos p JOIN folders f ON f.id = p.folder_id
             WHERE p.missing = 0 AND p.added_at >= ?1
             ORDER BY p.added_at DESC, p.filename ASC",
        )?;
        let rows = stmt.query_map(params![age_threshold], |r| {
            let photo = map_photo(r)?;
            let folder = Folder {
                id: r.get(19)?,
                path: r.get(20)?,
                name: r.get(21)?,
                mtime: r.get(22)?,
                year: r.get(23)?,
            };
            Ok((photo, folder))
        })?;

        // Group, applying the per-root first-scan boundary.
        let mut order: Vec<i64> = Vec::new();
        let mut folders: std::collections::HashMap<i64, Folder> =
            std::collections::HashMap::new();
        let mut grouped: std::collections::HashMap<i64, Vec<Photo>> =
            std::collections::HashMap::new();
        for row in rows {
            let (photo, folder) = row?;
            // Find the owning root by matching path prefix; use its boundary.
            let boundary = roots
                .iter()
                .filter(|root| {
                    folder.path == root.path
                        || folder.path.starts_with(&format!(
                            "{}{}",
                            root.path,
                            std::path::MAIN_SEPARATOR
                        ))
                })
                .map(|root| root.first_scan_done_at)
                .max()
                .unwrap_or(0);
            // Boundary 0 means the first scan has not completed yet: nothing is
            // "new" until the initial scan finishes. Strictly-after comparison
            // avoids counting photos inserted in the same second the scan
            // completed (which belong to the initial import).
            if boundary == 0 || photo.added_at <= boundary {
                continue;
            }
            if !grouped.contains_key(&folder.id) {
                order.push(folder.id);
                folders.insert(folder.id, folder);
            }
            grouped.entry(photo.folder_id).or_default().push(photo);
        }

        let mut out = Vec::new();
        for fid in order {
            if let (Some(folder), Some(photos)) =
                (folders.remove(&fid), grouped.remove(&fid))
            {
                out.push((folder, photos));
            }
        }
        Ok(out)
    }

    /// The oldest `added_at` that still counts as new. It is the later of the
    /// age limit and the time of the last "Clear New Files".
    fn new_files_threshold(&self, max_age_secs: i64) -> i64 {
        let cleared: i64 = self
            .get_setting(NEW_FILES_CLEARED_KEY, "0")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        (now() - max_age_secs).max(cleared + 1)
    }

    /// Mark all current new files as not new. Later additions are new again.
    pub fn clear_new_files(&self) -> Result<()> {
        self.set_setting(NEW_FILES_CLEARED_KEY, &now().to_string())?;
        self.invalidate_count_cache();
        Ok(())
    }

    /// The number of "new files" across the whole library (see
    /// `new_photos_grouped`). Used for the sidebar count.
    ///
    /// This is a scalar query, not a materialization of every candidate row.
    /// For each candidate photo it finds the owning root boundary with a
    /// correlated subquery (the max `first_scan_done_at` of any root whose path
    /// is a prefix of the folder path) and counts photos added strictly after
    /// that non-zero boundary. This mirrors `new_photos_grouped` without loading
    /// and sorting the rows, which is the slow path on a huge library.
    pub fn new_photos_count(&self, max_age_secs: i64) -> Result<i64> {
        if let Some((age, n)) = self.count_cache.lock().unwrap().new_files {
            if age == max_age_secs {
                return Ok(n);
            }
        }
        let age_threshold = self.new_files_threshold(max_age_secs);
        let sep = std::path::MAIN_SEPARATOR.to_string();
        let conn = self.read_lock();
        // Short-circuit: if no root has finished its first scan yet, nothing can
        // be "new" (a photo is new only after its root's boundary, which is 0
        // until the first full scan completes). This skips the heavy join and
        // correlated subquery during the initial import, when nearly every row
        // would otherwise be a candidate.
        let max_boundary: i64 = conn.query_row(
            "SELECT COALESCE(MAX(first_scan_done_at), 0) FROM library_folders",
            [],
            |r| r.get(0),
        )?;
        if max_boundary == 0 {
            self.count_cache.lock().unwrap().new_files = Some((max_age_secs, 0));
            return Ok(0);
        }
        let n: i64 = conn.query_row(
            "SELECT COUNT(*)
             FROM photos p JOIN folders f ON f.id = p.folder_id
             WHERE p.missing = 0 AND p.added_at >= ?1
               AND p.added_at > (
                   SELECT COALESCE(MAX(lf.first_scan_done_at), 0)
                   FROM library_folders lf
                   WHERE f.path = lf.path
                      OR f.path LIKE lf.path || ?2 || '%'
               )
               AND (
                   SELECT COALESCE(MAX(lf.first_scan_done_at), 0)
                   FROM library_folders lf
                   WHERE f.path = lf.path
                      OR f.path LIKE lf.path || ?2 || '%'
               ) > 0",
            params![age_threshold, sep],
            |r| r.get(0),
        )?;
        self.count_cache.lock().unwrap().new_files = Some((max_age_secs, n));
        Ok(n)
    }


    /// All photos for a folder ordered by taken date then name.
    pub fn photos_in_folder(&self, folder_id: i64) -> Result<Vec<Photo>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id, folder_id, path, filename, size, mod_time, taken_at, width, height, hash, thumb_ready, orientation, ai_status, scan_state, missing, added_at, phash, skip_face_scan, media_type
             FROM photos WHERE folder_id = ?1 ORDER BY taken_at ASC, filename ASC",
        )?;
        let rows = stmt.query_map(params![folder_id], map_photo)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// All photos in a directory and its subdirectories, ordered by taken date
    /// then name. Backs the synthetic "New folders" directory nodes, which have
    /// no folder row of their own. When `unassigned_only` is true, the query
    /// skips folders that are in an album.
    pub fn photos_under_dir(&self, dir: &str, unassigned_only: bool) -> Result<Vec<Photo>> {
        let prefix = descendant_prefix(dir);
        let filter = if unassigned_only {
            " AND NOT EXISTS (SELECT 1 FROM album_folders af WHERE af.folder_id = f.id)"
        } else {
            ""
        };
        let conn = self.read_lock();
        // CROSS JOIN makes SQLite check the folder path before it reads the photos.
        let mut stmt = conn.prepare(&format!(
            "SELECT p.id, p.folder_id, p.path, p.filename, p.size, p.mod_time, p.taken_at, p.width, p.height, p.hash, p.thumb_ready, p.orientation, p.ai_status, p.scan_state, p.missing, p.added_at, p.phash, p.skip_face_scan, p.media_type
             FROM folders f CROSS JOIN photos p ON f.id = p.folder_id
             WHERE (f.path = ?1 OR instr(f.path, ?2) = 1) AND p.missing = 0{filter}
             ORDER BY p.taken_at ASC, p.filename ASC"
        ))?;
        let rows = stmt.query_map(params![dir, prefix], map_photo)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Load a single photo by id.
    pub fn photo_by_id(&self, id: i64) -> Result<Option<Photo>> {
        let conn = self.lock();
        let p = conn
            .query_row(
                "SELECT id, folder_id, path, filename, size, mod_time, taken_at, width, height, hash, thumb_ready, orientation, ai_status, scan_state, missing, added_at, phash, skip_face_scan, media_type
                 FROM photos WHERE id = ?1",
                params![id],
                map_photo,
            )
            .optional()?;
        Ok(p)
    }

    /// The photo index of every folder, in one query: folder id -> (file path
    /// -> (photo id, size, missing)). Reconciliation reads it one time.
    #[allow(clippy::type_complexity)]
    #[cfg(test)]
    pub fn photo_index_all(
        &self,
    ) -> Result<std::collections::HashMap<i64, std::collections::HashMap<String, (i64, i64, bool)>>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare("SELECT folder_id, path, id, size, missing FROM photos")?;
        let mut rows = stmt.query([])?;
        let mut out: std::collections::HashMap<i64, std::collections::HashMap<String, (i64, i64, bool)>> = std::collections::HashMap::new();
        while let Some(r) = rows.next()? {
            out.entry(r.get(0)?)
                .or_default()
                .insert(r.get(1)?, (r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0));
        }
        Ok(out)
    }

    /// The photo index of the given folders only: folder id -> (file path ->
    /// row). Reconciliation reads the changed folders.
    #[allow(clippy::type_complexity)]
    pub fn photo_index_for_folders(
        &self,
        folder_ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, std::collections::HashMap<String, IndexRow>>> {
        let mut out: std::collections::HashMap<i64, std::collections::HashMap<String, IndexRow>> =
            std::collections::HashMap::new();
        if folder_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_lock();
        let mut stmt = conn.prepare_cached(
            "SELECT path, id, size, mod_time, missing, hash FROM photos WHERE folder_id = ?1",
        )?;
        for fid in folder_ids {
            let map = out.entry(*fid).or_default();
            let mut rows = stmt.query(params![fid])?;
            while let Some(r) = rows.next()? {
                let row = IndexRow {
                    id: r.get(1)?,
                    size: r.get(2)?,
                    mod_time: r.get(3)?,
                    missing: r.get::<_, i64>(4)? != 0,
                    hash: r.get(5)?,
                };
                map.insert(r.get(0)?, row);
            }
        }
        Ok(out)
    }

    /// Every directory from the last reconcile walk: path -> mtime in ns.
    pub fn scan_dirs(&self) -> Result<std::collections::HashMap<String, i64>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare("SELECT path, mtime_ns FROM scan_dirs")?;
        let mut rows = stmt.query([])?;
        let mut out = std::collections::HashMap::new();
        while let Some(r) = rows.next()? {
            out.insert(r.get(0)?, r.get(1)?);
        }
        Ok(out)
    }

    /// Used by the benchmarks only.
    #[cfg(test)]
    /// A map of file path to (photo id, size, missing) for every photo in a
    /// folder. Used by reconciliation to diff disk against the database.
    pub fn photo_index_for_folder(
        &self,
        folder_id: i64,
    ) -> Result<std::collections::HashMap<String, (i64, i64, bool)>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare("SELECT path, id, size, missing FROM photos WHERE folder_id = ?1")?;
        let rows = stmt.query_map(params![folder_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)? != 0,
            ))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (path, id, size, missing) = row?;
            out.insert(path, (id, size, missing));
        }
        Ok(out)
    }

    /// Re-point a photo row at a new path (used when a missing file reappears
    /// under a new name/location — a move/rename — so tags and edits follow it).
    pub fn move_photo_path(&self, id: i64, new_folder_id: i64, new_path: &str, new_name: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET folder_id = ?1, path = ?2, filename = ?3, missing = 0 WHERE id = ?4",
            params![new_folder_id, new_path, new_name, id],
        )?;
        Ok(())
    }

    /// A map of file path to content hash for all photos whose parent directory
    /// is `dir`. Used by the raw folder view to reuse scanned thumbnails.
    pub fn hashes_by_dir(&self, dir: &str) -> Result<std::collections::HashMap<String, String>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.path, p.hash FROM photos p
             JOIN folders f ON f.id = p.folder_id
             WHERE f.path = ?1",
        )?;
        let rows = stmt.query_map(params![dir], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = std::collections::HashMap::new();
        for row in rows {
            let (path, hash) = row?;
            out.insert(path, hash);
        }
        Ok(out)
    }

    /// Mark whether a photo's thumbnail has been generated.
    #[allow(dead_code)] // Kept API; thumbnails are cached by hash, not by this flag.
    pub fn set_thumb_ready(&self, photo_id: i64, ready: bool) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET thumb_ready = ?1 WHERE id = ?2",
            params![ready as i64, photo_id],
        )?;
        Ok(())
    }

    /// Store the user-applied rotation (degrees clockwise, normalized to
    /// 0/90/180/270). Never written to disk; lives only in the database.
    pub fn set_orientation(&self, photo_id: i64, degrees: i32) -> Result<()> {
        let degrees = ((degrees % 360) + 360) % 360;
        let conn = self.lock();
        conn.execute(
            "UPDATE photos SET orientation = ?1 WHERE id = ?2",
            params![degrees, photo_id],
        )?;
        Ok(())
    }

    /// The stored value for `key`, or `def` if unset.
    pub fn get_setting(&self, key: &str, def: &str) -> Result<String> {
        let conn = self.read_lock();
        let v: Option<String> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.unwrap_or_else(|| def.to_string()))
    }

    /// Store a value for `key`.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// The recent-use id list under `key`, newest first.
    pub fn recent_ids(&self, key: &str) -> Vec<i64> {
        self.get_setting(key, "")
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| s.trim().parse().ok())
            .collect()
    }

    /// Move `id` to the front of the recent-use list under `key`. Keep at
    /// most 3 ids. Do not write when `id` is already first.
    pub fn note_recent(&self, key: &str, id: i64) {
        let mut ids = self.recent_ids(key);
        if ids.first() == Some(&id) {
            return;
        }
        ids.retain(|&x| x != id);
        ids.insert(0, id);
        ids.truncate(3);
        let v: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        let _ = self.set_setting(key, &v.join(","));
    }

    /// Record the scan status for a folder.
    pub fn set_scan_state(&self, folder_id: i64, status: ScanStatus) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO scan_state(folder_id, last_scanned, status) VALUES(?1, ?2, ?3)
             ON CONFLICT(folder_id) DO UPDATE SET last_scanned=excluded.last_scanned, status=excluded.status",
            params![folder_id, now(), status.as_str()],
        )?;
        Ok(())
    }
}

/// The text that starts the path of every descendant of `dir`.
pub(super) fn descendant_prefix(dir: &str) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    format!("{}{sep}", dir.trim_end_matches(sep))
}

/// Map a photo row (16 columns, in schema order) to a `Photo`.
pub(super) fn map_photo(r: &rusqlite::Row) -> rusqlite::Result<Photo> {
    Ok(Photo {
        is_video: r.get(18)?,
        id: r.get(0)?,
        folder_id: r.get(1)?,
        path: r.get(2)?,
        filename: r.get(3)?,
        size: r.get(4)?,
        mod_time: r.get(5)?,
        taken_at: r.get(6)?,
        width: r.get(7)?,
        height: r.get(8)?,
        hash: r.get(9)?,
        thumb_ready: r.get::<_, i64>(10)? != 0,
        orientation: r.get(11)?,
        ai_status: crate::model::AiStatus::from_i64(r.get::<_, i64>(12)?),
        scan_state: crate::model::PhotoScanState::from_i64(r.get::<_, i64>(13)?),
        missing: r.get::<_, i64>(14)? != 0,
        added_at: r.get(15)?,
        phash: r.get::<_, i64>(16)? as u64,
        skip_face_scan: r.get::<_, i64>(17)? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Folder, Photo};

    fn temp_lib() -> (Library, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "pichouse-lib-{}-{:?}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&p);
        (Library::open_at(&p).unwrap(), p)
    }

    #[test]
    fn root_removal_and_under_dir_match_paths_literally() {
        let (lib, path) = temp_lib();
        let dirs = ["Trip_2025", "Trip-2025", "trip_2025", "Trip%2025", "Trip_2026"];
        let mut ids = Vec::new();
        for d in dirs {
            let dir = format!("/pics/{d}/day1");
            let fid = lib
                .upsert_folder(&Folder {
                    path: dir.clone(),
                    name: "day1".into(),
                    ..Default::default()
                })
                .unwrap();
            let id = lib
                .upsert_photo_structure(&Photo {
                    folder_id: fid,
                    path: format!("{dir}/a.jpg"),
                    filename: "a.jpg".into(),
                    ..Default::default()
                })
                .unwrap();
            lib.set_photo_edit(&crate::model::PhotoEdit {
                photo_id: id,
                brightness: 10,
                ..Default::default()
            })
            .unwrap();
            ids.push(id);
        }

        let under = lib.photos_under_dir("/pics/Trip_2025", false).unwrap();
        assert_eq!(under.iter().map(|p| p.id).collect::<Vec<_>>(), vec![ids[0]]);
        assert_eq!(lib.photos_under_dir("/pics/Trip%2025", false).unwrap().len(), 1);
        let album = lib.create_album("Trip", 0).unwrap();
        lib.add_folder_to_album(under[0].folder_id, album).unwrap();
        assert!(lib.photos_under_dir("/pics/Trip_2025", true).unwrap().is_empty());
        assert_eq!(lib.photos_under_dir("/pics", true).unwrap().len(), 4);

        lib.remove_library_folder("/pics/Trip_2025").unwrap();
        assert!(lib.photo_by_id(ids[0]).unwrap().is_none());
        let edits = lib.photo_edits_for_photos(&ids).unwrap();
        assert_eq!(edits.len(), 4);
        for id in &ids[1..] {
            assert_eq!(edits[id].brightness, 10);
        }

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn new_files_respects_first_scan_boundary() {
        let (lib, path) = temp_lib();
        let root = "/tmp/pichouse-newfiles-root";
        lib.add_library_folder(root).unwrap();
        let fid = lib
            .upsert_folder(&Folder {
                path: format!("{root}/sub"),
                name: "sub".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();

        // Photo added during the initial scan (before boundary).
        let before = lib
            .upsert_photo_structure(&Photo {
                folder_id: fid,
                path: format!("{root}/sub/old.jpg"),
                filename: "old.jpg".into(),
                ..Default::default()
            })
            .unwrap();

        // Complete the first scan: sets the boundary to "now".
        lib.mark_first_scan_done(root).unwrap();

        // Before the boundary there are no new files.
        assert_eq!(lib.new_photos_count(3600).unwrap(), 0);

        // Ensure the next insert lands in a later second than the boundary
        // (added_at is second-granularity; "new" is strictly after the scan).
        std::thread::sleep(std::time::Duration::from_millis(1100));

        // A photo added after the boundary is "new".
        let after = lib
            .upsert_photo_structure(&Photo {
                folder_id: fid,
                path: format!("{root}/sub/new.jpg"),
                filename: "new.jpg".into(),
                ..Default::default()
            })
            .unwrap();
        assert_ne!(before, after);

        let groups = lib.new_photos_grouped(3600).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0.id, fid);
        assert_eq!(groups[0].1.len(), 1);
        assert_eq!(groups[0].1[0].filename, "new.jpg");
        assert_eq!(lib.new_photos_count(3600).unwrap(), 1);

        // A very small age window drops it (age-based expiry).
        assert_eq!(lib.new_photos_count(-1).unwrap(), 0);
        // Clear New Files: the photo is no longer new.
        lib.clear_new_files().unwrap();
        assert_eq!(lib.new_photos_count(3600).unwrap(), 0);
        assert!(lib.new_photos_grouped(3600).unwrap().is_empty());

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn enrichment_under_root_is_scoped_by_prefix() {
        let (lib, path) = temp_lib();

        let root_a = "/tmp/pichouse-root-a";
        let root_b = "/tmp/pichouse-root-a-other";
        lib.add_library_folder(root_a).unwrap();
        lib.add_library_folder(root_b).unwrap();

        let fid_a = lib
            .upsert_folder(&Folder {
                path: format!("{root_a}/sub"),
                name: "sub".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        let fid_b = lib
            .upsert_folder(&Folder {
                path: format!("{root_b}/sub"),
                name: "sub".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();

        let a1 = lib
            .upsert_photo_structure(&Photo {
                folder_id: fid_a,
                path: format!("{root_a}/sub/a.jpg"),
                filename: "a.jpg".into(),
                ..Default::default()
            })
            .unwrap();
        let b1 = lib
            .upsert_photo_structure(&Photo {
                folder_id: fid_b,
                path: format!("{root_b}/sub/b.jpg"),
                filename: "b.jpg".into(),
                ..Default::default()
            })
            .unwrap();

        // root_b's path is not a proper subdirectory of root_a even though it
        // shares the same string prefix; it must not leak into root_a's list.
        let under_a = lib.photos_needing_enrichment_under(root_a).unwrap();
        assert_eq!(under_a, vec![a1]);
        assert_eq!(lib.pending_enrichment_count_under(root_a).unwrap(), under_a.len());

        let under_b = lib.photos_needing_enrichment_under(root_b).unwrap();
        assert_eq!(under_b, vec![b1]);

        // Enriching a's photo removes it from the pending list.
        lib.enrich_photo(a1, 0, 1, 1, "hash", 0).unwrap();
        assert!(lib.photos_needing_enrichment_under(root_a).unwrap().is_empty());
        assert_eq!(lib.pending_enrichment_count_under(root_a).unwrap(), 0);
        assert_eq!(lib.pending_enrichment_count_under(root_b).unwrap(), 1);

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[test]
    fn enrichment_in_is_scoped_to_folder_set() {
        let (lib, path) = temp_lib();
        let root = "/tmp/pichouse-enrich-in-root";
        lib.add_library_folder(root).unwrap();

        let mk_folder = |name: &str| -> i64 {
            lib.upsert_folder(&Folder {
                path: format!("{root}/{name}"),
                name: name.into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap()
        };
        let f1 = mk_folder("a");
        let f2 = mk_folder("b");
        let f3 = mk_folder("c");

        let mk_photo = |folder_id: i64, name: &str| -> i64 {
            lib.upsert_photo_structure(&Photo {
                folder_id,
                path: format!("{root}/{name}"),
                filename: name.into(),
                ..Default::default()
            })
            .unwrap()
        };
        let p1 = mk_photo(f1, "a1.jpg");
        let p2 = mk_photo(f2, "b1.jpg");
        let _p3 = mk_photo(f3, "c1.jpg");

        // An empty folder set never needs enrichment.
        assert!(lib.photos_needing_enrichment_in(&[]).unwrap().is_empty());
        assert!(!lib.any_pending_enrichment_in(&[]).unwrap());
        assert!(lib.any_pending_enrichment_in(&[f1, f2]).unwrap());

        // Only photos in the requested folders come back, not f3's.
        let mut got = lib.photos_needing_enrichment_in(&[f1, f2]).unwrap();
        got.sort();
        let mut want = vec![p1, p2];
        want.sort();
        assert_eq!(got, want);

        // Enriching p1 drops it from the pending set scoped to its folder.
        lib.enrich_photo(p1, 0, 1, 1, "hash", 0).unwrap();
        assert_eq!(lib.photos_needing_enrichment_in(&[f1]).unwrap(), Vec::<i64>::new());
        assert_eq!(lib.photos_needing_enrichment_in(&[f1, f2]).unwrap(), vec![p2]);
        assert!(!lib.any_pending_enrichment_in(&[f1]).unwrap());
        assert!(lib.any_pending_enrichment_in(&[f1, f2]).unwrap());
        lib.set_photo_missing(p2, true).unwrap();
        assert!(!lib.any_pending_enrichment_in(&[f1, f2]).unwrap());
        assert_eq!(lib.pending_enrichment_count_under(root).unwrap(), 1);
        assert_eq!(lib.earliest_taken_at(f1).unwrap(), None);
        lib.enrich_photo(p1, 123, 1, 1, "hash", 0).unwrap();
        assert_eq!(lib.earliest_taken_at(f1).unwrap(), Some(123));

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }
}
