//! Matching and storage for the "Stash metadata backfill" milestone: pairs
//! a `crate::stashapp_db::StashScene` with a pichouse video row and records
//! the match in `stash_matches`. See issue #40 on that Gitea milestone.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, OptionalExtension};

use crate::model::Photo;
use crate::stashapp_db::{FileFingerprint, StashScene};
use crate::stashbox::Provider;

use super::{library::map_photo, library::now, Library, Result};

impl rusqlite::ToSql for Provider {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok((*self as i64).into())
    }
}

impl rusqlite::types::FromSql for Provider {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        match value.as_i64()? {
            0 => Ok(Self::StashDb),
            1 => Ok(Self::FansDb),
            n => Err(rusqlite::types::FromSqlError::OutOfRange(n)),
        }
    }
}

const PHOTO_COLS: &str = "p.id, p.folder_id, p.path, p.filename, p.size, p.mod_time, p.taken_at, \
     p.width, p.height, p.hash, p.thumb_ready, p.orientation, p.ai_status, p.scan_state, \
     p.missing, p.added_at, p.phash, p.skip_face_scan, p.media_type";

fn map_stash_match(r: &rusqlite::Row) -> rusqlite::Result<StashMatch> {
    let performers: String = r.get("performers")?;
    let tags: String = r.get("tags")?;
    Ok(StashMatch {
        provider: r.get("provider")?,
        stash_scene_id: r.get("stash_scene_id")?,
        title: r.get("title")?,
        studio: r.get("studio")?,
        release_date: r.get("release_date")?,
        performers: serde_json::from_str(&performers).unwrap_or_default(),
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        source: r.get("source")?,
        distance: r.get::<_, Option<i64>>("distance")?.map(|d| d as u32),
        confirmed: r.get("confirmed")?,
    })
}

/// A video's filename and size must match exactly. Its duration may differ
/// by this many milliseconds: Stash and pichouse probe with different
/// tools, so exact equality is too strict for otherwise-identical files.
const DURATION_TOLERANCE_MS: i64 = 500;

/// A tie-break phash match counts only within this Hamming distance, the
/// same threshold stash-app's own duplicate detector uses
/// (`pkg/utils/phash.go::FindDuplicates`).
const HAMMING_THRESHOLD: u32 = 8;

#[derive(Default)]
pub struct StashBadges {
    pub matched: HashSet<i64>,
    pub fans: HashSet<i64>,
    pub fingerprinted: HashSet<i64>,
}

#[derive(Clone, Debug)]
pub enum FingerprintScope {
    Library,
    Folder(i64),
    Album(i64),
    VirtualAlbum(i64),
    UnassignedDirectory(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LookupMode {
    Normal,
    Retry,
}

pub struct StashCandidate {
    pub scene: StashScene,
    pub distance: u32,
    pub scene_ms: Option<i64>,
}

pub enum LookupResult<'a> {
    Candidates(&'a [StashCandidate]),
    NoMatch,
    ApiError,
}

#[derive(Debug, PartialEq, Eq)]
pub struct FingerprintStats {
    pub total: usize,
    pub cached: usize,
    pub matched: usize,
    pub ready: usize,
    pub no_duration: usize,
}

/// The result of matching a batch of `StashScene`s against the library.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ImportStats {
    pub matched: usize,
    /// Already recorded in `stash_matches` from an earlier run; not
    /// reprocessed (see [`Library::scene_already_matched`]).
    pub already_matched: usize,
    /// The scene's file is not present in pichouse at all.
    pub skipped_no_candidate: usize,
    /// More than one candidate, and no phash tie-break resolved it.
    pub skipped_ambiguous: usize,
}

/// A matched Stash scene, as stored on one video.
#[derive(Debug, Clone, PartialEq)]
pub struct StashMatch {
    pub provider: Provider,
    pub stash_scene_id: String,
    pub title: Option<String>,
    pub studio: Option<String>,
    pub release_date: Option<String>,
    pub performers: Vec<String>,
    pub tags: Vec<String>,
    pub source: String,
    pub distance: Option<u32>,
    /// Always `true` for a `"stash_local"` match (exact, never reviewed).
    /// For a `"stashdb_api"` match, `true` once the user accepts it in the
    /// review queue.
    pub confirmed: bool,
}

/// A pending scene and the identity of any metadata that acceptance would replace.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingMatch {
    pub photo: Photo,
    pub stash_match: StashMatch,
    pub duration_ms: Option<i64>,
    pub local_hash: Option<u64>,
    pub fingerprint_duration_ms: Option<i64>,
    pub scene_duration_ms: Option<i64>,
    pub replacing: Option<(Provider, String)>,
}

impl Library {
    /// Candidate video rows for a Stash scene's primary file: the same
    /// filename and size exactly, and a duration within
    /// [`DURATION_TOLERANCE_MS`]. Matches by filename, not full path: the
    /// two libraries' absolute paths differ, since files were reorganized
    /// when moved into pichouse.
    pub fn videos_by_filename_size_duration(
        &self,
        basename: &str,
        size: i64,
        duration_ms: i64,
    ) -> Result<Vec<Photo>> {
        let conn = self.read_lock();
        let sql = format!(
            "SELECT {PHOTO_COLS} FROM photos p \
             JOIN video_metadata vm ON vm.photo_id = p.id \
             WHERE p.media_type = 1 AND p.missing = 0 AND p.filename = ?1 AND p.size = ?2 \
             AND ABS(vm.duration_ms - ?3) <= ?4"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![basename, size, duration_ms, DURATION_TOLERANCE_MS],
            map_photo,
        )?;
        let mut v = Vec::new();
        for row in rows {
            v.push(row?);
        }
        Ok(v)
    }

    /// Different files can have the same Stash scene ID.
    fn scene_already_matched(&self, scene: &StashScene) -> Result<bool> {
        let conn = self.read_lock();
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM (SELECT photo_id,stash_scene_id,provider,source FROM stash_matches
             UNION ALL SELECT photo_id,stash_scene_id,provider,source FROM stash_candidates) m
             JOIN photos p ON p.id = m.photo_id
             JOIN video_metadata vm ON vm.photo_id = p.id
             WHERE m.stash_scene_id = ?1 AND m.source = 'stash_local' AND m.provider = ?6
             AND p.media_type = 1 AND p.missing = 0 AND p.filename = ?2 AND p.size = ?3
             AND ABS(vm.duration_ms - ?4) <= ?5)",
            params![scene.stash_id, scene.basename, scene.size, scene.duration_ms, DURATION_TOLERANCE_MS, scene.provider],
            |r| r.get::<_, bool>(0),
        )
        .map_err(Into::into)
    }

    /// Stage a cross-service replacement for review. Only one record can be active.
    pub fn insert_stash_match(
        &self,
        photo_id: i64,
        scene: &StashScene,
        source: &str,
        distance: Option<u32>,
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        if Self::other_match(&tx, photo_id, scene.provider)?.is_some() {
            Self::queue_candidate(&tx, photo_id, scene.provider, source, scene, distance, None)?;
        } else {
            Self::write_stash_match(&tx, photo_id, scene.provider, scene, source, distance)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn other_match(conn: &rusqlite::Connection, id: i64, provider: Provider) -> Result<Option<(Provider, String)>> {
        Ok(conn.query_row("SELECT provider,stash_scene_id FROM stash_matches WHERE photo_id=?1 AND provider<>?2",
            params![id, provider], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    fn queue_candidate(conn: &rusqlite::Connection, id: i64, provider: Provider, source: &str,
        scene: &StashScene, distance: Option<u32>, scene_ms: Option<i64>) -> Result<()> {
        conn.execute("INSERT OR REPLACE INTO stash_candidates(photo_id,provider,source,matched_at,stash_scene_id,title,studio,
            release_date,performers,tags,distance,fingerprint_duration_ms,scene_duration_ms)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![id, provider, source, now(), scene.stash_id, scene.title, scene.studio, scene.date,
                serde_json::json!(scene.performers).to_string(), serde_json::json!(scene.tags).to_string(),
                distance, scene.duration_ms, scene_ms])?;
        Ok(())
    }

    fn write_stash_match(
        conn: &rusqlite::Connection,
        photo_id: i64,
        provider: Provider,
        scene: &StashScene,
        source: &str,
        distance: Option<u32>,
    ) -> Result<()> {
        let performers = serde_json::to_string(&scene.performers).unwrap_or_else(|_| "[]".into());
        let tags = serde_json::to_string(&scene.tags).unwrap_or_else(|_| "[]".into());
        // Conflicting local imports go to the review queue before this step.
        let confirmed = source == "stash_local";
        conn.execute(
            "INSERT OR REPLACE INTO stash_matches \
             (photo_id, stash_scene_id, title, studio, release_date, performers, tags, source, distance, matched_at, confirmed, provider) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                photo_id,
                scene.stash_id,
                scene.title,
                scene.studio,
                scene.date,
                performers,
                tags,
                source,
                distance.map(|d| d as i64),
                now(),
                confirmed,
                provider,
            ],
        )?;
        Ok(())
    }

    /// The matched Stash scene for one video, if any.
    pub fn stash_match(&self, photo_id: i64) -> Result<Option<StashMatch>> {
        let conn = self.read_lock();
        conn.query_row(
            "SELECT * FROM stash_matches WHERE photo_id = ?1",
            params![photo_id],
            map_stash_match,
        )
        .optional()
        .map_err(Into::into)
    }

    /// Each group contains the candidates for one video. Sort ties by scene ID.
    pub fn pending_stash_matches(&self, provider: Provider) -> Result<Vec<Vec<PendingMatch>>> {
        Self::pending_groups(&self.read_lock(), None, provider)
    }

    #[cfg(test)]
    fn unconfirmed_stashdb_api_matches(&self) -> Result<Vec<Vec<PendingMatch>>> {
        self.pending_stash_matches(Provider::StashDb)
    }

    pub fn stash_conflicts(&self, provider: Provider) -> Result<usize> {
        Ok(self.read_lock().query_row("SELECT count(DISTINCT c.photo_id) FROM stash_candidates c
            JOIN stash_matches m ON m.photo_id=c.photo_id WHERE c.provider=?1 AND m.provider<>c.provider",
            [provider], |r| r.get(0))?)
    }

    fn pending_groups(conn: &rusqlite::Connection, id: Option<i64>, provider: Provider) -> Result<Vec<Vec<PendingMatch>>> {
        let sql = format!(
            "WITH pending AS (
                SELECT photo_id, stash_scene_id, title, studio, release_date, performers, tags,
                       distance, fingerprint_duration_ms, scene_duration_ms, matched_at, provider, source
                FROM stash_matches WHERE provider=?2 AND confirmed = 0
                UNION ALL
                SELECT c.photo_id, c.stash_scene_id, c.title, c.studio, c.release_date, c.performers, c.tags,
                       c.distance, c.fingerprint_duration_ms, c.scene_duration_ms, c.matched_at, c.provider, c.source
                FROM stash_candidates c WHERE c.provider=?2
             ) SELECT {PHOTO_COLS}, m.*, 0 AS confirmed, v.duration_ms, v.stash_phash,
                 active.provider AS replacing_provider, active.stash_scene_id AS replacing_id
             FROM pending m JOIN photos p ON p.id = m.photo_id
             LEFT JOIN video_metadata v ON v.photo_id = p.id
             LEFT JOIN stash_matches active ON active.photo_id=p.id AND active.provider<>m.provider
             WHERE ?1 IS NULL OR p.id = ?1
             ORDER BY max(m.matched_at) OVER (PARTITION BY p.id) DESC, p.id, m.stash_scene_id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![id, provider], |r| Ok(PendingMatch {
            photo: map_photo(r)?, stash_match: map_stash_match(r)?, duration_ms: r.get("duration_ms")?,
            local_hash: r.get::<_, Option<i64>>("stash_phash")?.filter(|&v| v != 0).map(|v| v as u64),
            fingerprint_duration_ms: r.get("fingerprint_duration_ms")?,
            scene_duration_ms: r.get("scene_duration_ms")?,
            replacing: r.get::<_, Option<Provider>>("replacing_provider")?.zip(r.get("replacing_id")?),
        }))?;
        let mut groups: Vec<Vec<PendingMatch>> = Vec::new();
        for row in rows {
            let item = row?;
            match groups.last_mut() {
                Some(group) if group[0].photo.id == item.photo.id => group.push(item),
                _ => groups.push(vec![item]),
            }
        }
        Ok(groups)
    }

    /// Replace a pending suggestion from before duration checks with all current choices.
    pub fn recheck_stash_candidates(&self, item: &PendingMatch, candidates: &[StashCandidate]) -> Result<Option<Vec<PendingMatch>>> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let id = item.photo.id;
        let removed = tx.execute("DELETE FROM stash_matches WHERE photo_id = ?1 AND stash_scene_id = ?2
            AND confirmed = 0 AND source = 'stashdb_api' AND fingerprint_duration_ms IS NULL
            AND EXISTS (SELECT 1 FROM video_metadata WHERE photo_id = ?1 AND stash_phash = ?3 AND duration_ms = ?4)",
            params![id, item.stash_match.stash_scene_id, item.local_hash.map(|h| h as i64), item.duration_ms])?;
        if removed == 0 { return Ok(None); }
        if candidates.is_empty() {
            tx.execute("INSERT OR REPLACE INTO stash_lookups(photo_id,checked_at,result) VALUES(?1,?2,'No match')", params![id, now()])?;
        } else if !Self::save_candidates(&tx, id, item.stash_match.provider, candidates)? {
            return Ok(None);
        }
        let group = Self::pending_groups(&tx, Some(id), item.stash_match.provider)?.pop().unwrap_or_default();
        tx.commit()?;
        Ok(Some(group))
    }

    /// An acceptance can replace only the exact record shown in the warning.
    pub fn review_pending(&self, item: &PendingMatch, accept: bool, replace: bool) -> Result<bool> {
        if accept && item.replacing.is_some() && !replace { return Ok(false); }
        self.decide_match(item.photo.id, item.stash_match.provider, &item.stash_match.stash_scene_id,
            accept, item.replacing.as_ref())
    }

    #[cfg(test)]
    pub fn review_stash_match(&self, photo_id: i64, scene_id: &str, accept: bool) -> Result<bool> {
        self.decide_match(photo_id, Provider::StashDb, scene_id, accept, None)
    }

    fn decide_match(&self, photo_id: i64, provider: Provider, scene_id: &str, accept: bool,
        expected: Option<&(Provider, String)>) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        if accept && Self::other_match(&tx, photo_id, provider)?.as_ref() != expected { return Ok(false); }
        let source: Option<String> = tx.query_row("SELECT source FROM stash_candidates
            WHERE photo_id = ?1 AND stash_scene_id = ?2 AND provider = ?3", params![photo_id, scene_id, provider], |r| r.get(0)).optional()?;
        let changed = if source.is_some() && accept {
            // The insert trigger removes every choice for this video. Preserve the lookup time.
            tx.execute("INSERT OR REPLACE INTO stash_matches (photo_id,stash_scene_id,title,studio,release_date,
                performers,tags,source,distance,matched_at,fingerprint_duration_ms,scene_duration_ms,confirmed,provider)
                SELECT c.photo_id,c.stash_scene_id,c.title,c.studio,c.release_date,c.performers,c.tags,
                       c.source,c.distance,COALESCE(l.checked_at,c.matched_at),c.fingerprint_duration_ms,c.scene_duration_ms,1,c.provider
                FROM stash_candidates c LEFT JOIN stash_lookups l ON c.photo_id = l.photo_id AND c.provider=l.provider
                WHERE c.photo_id = ?1 AND c.stash_scene_id = ?2 AND c.provider=?3", params![photo_id, scene_id, provider])? == 1
        } else if source.is_some() {
            tx.execute("DELETE FROM stash_candidates WHERE photo_id = ?1 AND provider = ?2", params![photo_id, provider])? > 0
        } else {
            let action = if accept { "UPDATE stash_matches SET confirmed = 1" } else { "DELETE FROM stash_matches" };
            tx.execute(&format!("{action} WHERE photo_id = ?1 AND stash_scene_id = ?2
                AND provider=?3 AND confirmed = 0"), params![photo_id, scene_id, provider])? == 1
        };
        if changed && !accept && source.as_deref() != Some("stash_local") {
            tx.execute("UPDATE stash_lookups SET result = 'Rejected' WHERE photo_id = ?1 AND provider=?2", params![photo_id, provider])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn stash_lookup(&self, photo_id: i64) -> Result<Option<(String, i64)>> {
        self.lookup_for(Provider::StashDb, photo_id)
    }

    pub fn lookup_for(&self, provider: Provider, photo_id: i64) -> Result<Option<(String, i64)>> {
        Ok(self.read_lock().query_row(
            "SELECT result, checked_at FROM stash_lookups WHERE photo_id = ?1 AND provider=?2", params![photo_id, provider],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?)
    }

    /// Ignore results for a file that changed while the request was in progress.
    #[cfg(test)]
    fn record_stash_lookup(&self, photo: &Photo, hash: u64, result: LookupResult<'_>) -> Result<bool> {
        self.record_lookup_for(Provider::StashDb, photo, hash, result)
    }

    pub fn record_lookup_for(&self, provider: Provider, photo: &Photo, hash: u64, result: LookupResult<'_>) -> Result<bool> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let current: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM photos p JOIN video_metadata v ON v.photo_id = p.id
             WHERE p.id = ?1 AND p.size = ?2 AND p.mod_time = ?3 AND v.stash_phash = ?4
             AND p.media_type = 1 AND NOT EXISTS (SELECT 1 FROM stash_matches WHERE photo_id = p.id AND provider=?5)
             AND NOT EXISTS (SELECT 1 FROM stash_candidates WHERE photo_id = p.id AND provider=?5))",
            params![photo.id, photo.size, photo.mod_time, hash as i64, provider], |r| r.get(0),
        )?;
        if !current { return Ok(false); }
        match result {
            LookupResult::Candidates(candidates) => {
                if !Self::save_candidates(&tx, photo.id, provider, candidates)? { return Ok(false); }
            }
            LookupResult::NoMatch | LookupResult::ApiError => {
                let label = if matches!(result, LookupResult::NoMatch) { "No match" } else { "API error" };
                tx.execute("INSERT OR REPLACE INTO stash_lookups(photo_id,checked_at,result,provider) VALUES(?1,?2,?3,?4)",
                    params![photo.id, now(), label, provider])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    fn save_candidates(tx: &rusqlite::Transaction<'_>, id: i64, provider: Provider, candidates: &[StashCandidate]) -> Result<bool> {
        let Some(first) = candidates.first() else { return Ok(false) };
        let local_ms = tx.query_row("SELECT duration_ms FROM video_metadata WHERE photo_id = ?1",
            [id], |r| r.get::<_, Option<i64>>(0))?.unwrap_or(0);
        if candidates.iter().any(|c| c.distance != first.distance || c.distance > HAMMING_THRESHOLD
            || !crate::stashbox::durations_match(local_ms, c.scene.duration_ms, c.scene_ms)) {
            return Ok(false);
        }
        if candidates.len() == 1 && Self::other_match(tx, id, provider)?.is_none() {
            Self::write_stash_match(tx, id, provider, &first.scene, provider.api_source(), Some(first.distance))?;
            tx.execute("UPDATE stash_matches SET fingerprint_duration_ms = ?1, scene_duration_ms = ?2 WHERE photo_id = ?3",
                params![first.scene.duration_ms, first.scene_ms, id])?;
        } else {
            tx.execute("INSERT OR REPLACE INTO stash_lookups(photo_id,checked_at,result,provider) VALUES(?1,?2,'Matched',?3)", params![id, now(), provider])?;
            for c in candidates {
                Self::queue_candidate(tx, id, provider, provider.api_source(), &c.scene, Some(c.distance), c.scene_ms)?;
            }
        }
        Ok(true)
    }

    /// Include cached and uncached videos. Exclude local matches and pending API matches.
    pub fn videos_without_stash_match(
        &self,
        scopes: &[FingerprintScope],
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<Photo>> {
        let rows = self.stash_lookup_queue(scopes, LookupMode::Normal, cancelled)?;
        Ok(rows.into_iter().map(|(photo, _)| photo).collect())
    }

    pub fn stash_lookup_queue(
        &self,
        scopes: &[FingerprintScope],
        mode: LookupMode,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<(Photo, i64)>> {
        self.lookup_queue_for(Provider::StashDb, scopes, mode, cancelled)
    }

    pub fn lookup_queue_for(&self, provider: Provider, scopes: &[FingerprintScope], mode: LookupMode,
        cancelled: impl Fn() -> bool) -> Result<Vec<(Photo, i64)>> {
        let service = provider as i64;
        let history = match mode {
            LookupMode::Normal => format!("NOT EXISTS (
                SELECT 1 FROM stash_lookups l WHERE l.photo_id = p.id AND l.provider = {service}
                AND l.result IN ('No match','Rejected') AND l.checked_at > unixepoch('now', '-30 days'))"),
            LookupMode::Retry => format!("EXISTS (
                SELECT 1 FROM stash_lookups l WHERE l.photo_id = p.id AND l.provider = {service} AND l.result IN ('No match','Rejected','API error'))"),
        };
        let condition = format!("(m.photo_id IS NULL OR m.provider <> {service}) AND NOT EXISTS
            (SELECT 1 FROM stash_candidates WHERE photo_id = p.id AND provider = {service}) AND {history}");
        self.stash_queue(scopes, &condition, cancelled)
    }

    pub fn stash_badges(&self, video_ids: &[i64]) -> Result<StashBadges> {
        let mut out = StashBadges::default();
        for chunk in video_ids.chunks(900) {
            let ph = vec!["?"; chunk.len()].join(",");
            let conn = self.read_lock();
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT p.id, m.provider, COALESCE(v.stash_phash, 0) <> 0
                 FROM photos p LEFT JOIN stash_matches m ON m.photo_id = p.id
                 LEFT JOIN video_metadata v ON v.photo_id = p.id
                 WHERE p.media_type = 1 AND p.id IN ({ph})"
            ))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<Provider>>(1)?, r.get::<_, bool>(2)?))
            })?;
            for row in rows {
                let (id, matched, fingerprinted) = row?;
                if matched.is_some() { out.matched.insert(id); }
                if matched == Some(Provider::FansDb) { out.fans.insert(id); }
                if fingerprinted { out.fingerprinted.insert(id); }
            }
        }
        Ok(out)
    }

    pub fn stash_fingerprint_stats(&self) -> Result<FingerprintStats> {
        let conn = self.read_lock();
        Ok(conn.query_row(
            "SELECT count(*), count(*) FILTER (WHERE v.stash_phash <> 0), count(m.photo_id),
                    count(*) FILTER (WHERE v.stash_phash <> 0 AND m.photo_id IS NULL
                        AND NOT EXISTS (SELECT 1 FROM stash_candidates WHERE photo_id = p.id)),
                    count(*) FILTER (WHERE COALESCE(v.stash_phash, 0) = 0 AND COALESCE(v.duration_ms, 0) <= 0)
             FROM photos p LEFT JOIN video_metadata v ON v.photo_id = p.id
             LEFT JOIN stash_matches m ON m.photo_id = p.id
             WHERE p.media_type = 1 AND p.missing = 0",
            [], |r| Ok(FingerprintStats {
                total: r.get(0)?, cached: r.get(1)?, matched: r.get(2)?, ready: r.get(3)?, no_duration: r.get(4)?,
            }),
        )?)
    }

    /// Include matched videos. A video with no duration must wait for the metadata worker.
    pub fn videos_needing_stash_fingerprint(
        &self,
        scopes: &[FingerprintScope],
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<(Photo, i64)>> {
        self.stash_queue(scopes, "v.stash_phash = 0 AND v.duration_ms > 0", cancelled)
    }

    fn stash_queue(
        &self,
        scopes: &[FingerprintScope],
        condition: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<Vec<(Photo, i64)>> {
        let mut videos = Vec::new();
        let mut identified = Vec::new();
        let mut seen = HashSet::new();
        for scope in scopes {
            if cancelled() { break; }
            let (filter, args): (String, Vec<Box<dyn rusqlite::ToSql>>) = match scope {
                FingerprintScope::Library => ("1".into(), vec![]),
                FingerprintScope::Folder(id) => ("p.folder_id = ?".into(), vec![Box::new(*id)]),
                FingerprintScope::Album(id) => (
                    "p.folder_id IN (WITH RECURSIVE tree(id) AS (
                        SELECT ? UNION SELECT a.id FROM albums a JOIN tree t ON a.parent_id = t.id
                     ) SELECT folder_id FROM album_folders WHERE album_id IN (SELECT id FROM tree))".into(),
                    vec![Box::new(*id)],
                ),
                FingerprintScope::VirtualAlbum(id) => {
                    let (sql, params) = self.virtual_album_member_sql(*id)?;
                    (format!("p.id IN ({sql})"), params)
                }
                FingerprintScope::UnassignedDirectory(path) => (
                    "p.folder_id IN (SELECT f.id FROM folders f WHERE (f.path = ? OR instr(f.path, ?) = 1)
                     AND NOT EXISTS (SELECT 1 FROM album_folders af WHERE af.folder_id = f.id))".into(),
                    vec![Box::new(path.clone()), Box::new(super::library::descendant_prefix(path))],
                ),
            };
            let conn = self.read_lock();
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT {PHOTO_COLS}, COALESCE(v.duration_ms, 0) AS fingerprint_duration,
                 m.photo_id IS NOT NULL AS identified FROM photos p
                 LEFT JOIN stash_matches m ON m.photo_id = p.id
                 LEFT JOIN video_metadata v ON v.photo_id = p.id
                 WHERE p.media_type = 1 AND p.missing = 0 AND ({condition})
                 AND ({filter}) ORDER BY p.id"
            ))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())), |r| {
                Ok((map_photo(r)?, r.get::<_, i64>("fingerprint_duration")?, r.get::<_, bool>("identified")?))
            })?;
            for row in rows {
                if cancelled() { break; }
                let (photo, duration, matched) = row?;
                if !seen.insert(photo.id) { continue; }
                let queue = if matched { &mut identified } else { &mut videos };
                queue.push((photo, duration));
            }
        }
        // Apply the priority across the full selection, including overlapping scopes.
        videos.append(&mut identified);
        Ok(videos)
    }

    /// Check both sides of the match before the first write. Never replace a saved hash.
    pub fn import_stash_fingerprints(
        &self,
        files: &[FileFingerprint],
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<ImportStats> {
        let mut stats = ImportStats::default();
        let mut candidates: HashMap<i64, (Photo, Option<u64>)> = HashMap::new();
        for (i, file) in files.iter().enumerate() {
            if cancelled() { return Ok(stats); }
            let mut found = self.videos_by_filename_size_duration(&file.basename, file.size, file.duration_ms)?;
            match found.len() {
                0 => stats.skipped_no_candidate += 1,
                1 => {
                    let photo = found.pop().unwrap();
                    let entry = candidates.entry(photo.id).or_insert((photo, Some(file.hash)));
                    if entry.1 != Some(file.hash) || file.hash == 0 {
                        entry.1 = None;
                    }
                }
                _ => stats.skipped_ambiguous += 1,
            }
            if i % 100 == 0 || i + 1 == files.len() { progress(i + 1, files.len()); }
        }
        let candidates: Vec<_> = candidates.into_values().collect();
        for batch in candidates.chunks(200) {
            if cancelled() { break; }
            let mut conn = self.lock();
            let tx = conn.transaction()?;
            for (photo, hash) in batch {
                match hash {
                    None => stats.skipped_ambiguous += 1,
                    Some(h) if save_fingerprint(&tx, photo, *h)? => stats.matched += 1,
                    Some(_) => stats.already_matched += 1,
                }
            }
            tx.commit()?;
        }
        Ok(stats)
    }

    /// Discard the result if the library changed while FFmpeg read the video.
    pub fn save_stash_fingerprint(&self, photo: &Photo, hash: u64) -> Result<bool> {
        save_fingerprint(&self.lock(), photo, hash)
    }

    /// The cached stash-box phash for one video, or `None` if never computed.
    pub fn cached_stash_phash(&self, photo_id: i64) -> Result<Option<u64>> {
        let conn = self.read_lock();
        let v: Option<i64> = conn
            .query_row(
                "SELECT stash_phash FROM video_metadata WHERE photo_id = ?1",
                params![photo_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.filter(|&v| v != 0).map(|v| v as u64))
    }

    /// Cache a computed stash-box phash for one video.
    pub fn set_stash_phash(&self, photo_id: i64, hash: u64) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE video_metadata SET stash_phash = ?1 WHERE photo_id = ?2",
            params![hash as i64, photo_id],
        )?;
        Ok(())
    }

    /// Match every `scene` against the library by filename, size and
    /// duration, inserting a `stash_matches` row (`source = "stash_local"`)
    /// for each scene that resolves to exactly one video. A scene already
    /// recorded from an earlier run is skipped (see
    /// [`Library::scene_already_matched`]), so a re-run only does new work.
    ///
    /// When a scene's file matches more than one video (for example
    /// duplicate copies in different folders), `stash_phash` breaks the tie:
    /// it should return a candidate's stash-box phash (computing and
    /// caching it via [`Library::cached_stash_phash`] /
    /// [`Library::set_stash_phash`] on a cache miss), or `None` if it could
    /// not be computed. The candidate with the lowest Hamming distance to
    /// the scene's own phash wins, if that distance is at most
    /// [`HAMMING_THRESHOLD`]. No qualifying candidate leaves the scene
    /// unmatched rather than guessing.
    ///
    /// `on_progress(done, total)` is called once per scene, whatever the
    /// outcome, so the caller can show a running count.
    pub fn import_stash_scenes(
        &self,
        scenes: &[StashScene],
        stash_phash: impl Fn(&Library, &Photo) -> Option<u64>,
        on_progress: impl FnMut(usize, usize),
    ) -> Result<ImportStats> {
        self.import_stash_scenes_cancellable(scenes, stash_phash, || false, on_progress)
    }

    pub fn import_stash_scenes_cancellable(
        &self,
        scenes: &[StashScene],
        stash_phash: impl Fn(&Library, &Photo) -> Option<u64>,
        cancelled: impl Fn() -> bool,
        mut on_progress: impl FnMut(usize, usize),
    ) -> Result<ImportStats> {
        let mut stats = ImportStats::default();
        let total = scenes.len();
        for (i, scene) in scenes.iter().enumerate() {
            if cancelled() { break; }
            if self.scene_already_matched(scene)? {
                stats.already_matched += 1;
                on_progress(i + 1, total);
                continue;
            }
            let candidates =
                self.videos_by_filename_size_duration(&scene.basename, scene.size, scene.duration_ms)?;
            match candidates.as_slice() {
                [] => stats.skipped_no_candidate += 1,
                [one] => {
                    self.insert_stash_match(one.id, scene, "stash_local", None)?;
                    stats.matched += 1;
                }
                many => {
                    let resolved = scene.phash.and_then(|scene_phash| {
                        let mut best = None;
                        let mut lowest = HAMMING_THRESHOLD + 1;
                        for p in many {
                            let h = stash_phash(self, p)?;
                            let distance = pichouse_playback::stashphash::hamming(h, scene_phash);
                            if distance < lowest {
                                lowest = distance;
                                best = Some((p, distance));
                            } else if distance == lowest {
                                best = None;
                            }
                        }
                        best
                    });
                    match resolved {
                        Some((photo, distance)) => {
                            self.insert_stash_match(photo.id, scene, "stash_local", Some(distance))?;
                            stats.matched += 1;
                        }
                        None => stats.skipped_ambiguous += 1,
                    }
                }
            }
            on_progress(i + 1, total);
        }
        Ok(stats)
    }
}

fn save_fingerprint(conn: &rusqlite::Connection, photo: &Photo, hash: u64) -> Result<bool> {
    if hash == 0 { return Ok(false); }
    Ok(conn.prepare_cached(
        "UPDATE video_metadata SET stash_phash = ?1 WHERE photo_id = ?2 AND stash_phash = 0
         AND EXISTS (SELECT 1 FROM photos WHERE id = ?2 AND size = ?3 AND mod_time = ?4
                     AND path = ?5 AND media_type = 1 AND missing = 0)",
    )?.execute(params![hash as i64, photo.id, photo.size, photo.mod_time, photo.path])? == 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Folder;

    fn scene(stash_id: &str, basename: &str, size: i64, duration_ms: i64) -> StashScene {
        StashScene {
            provider: Provider::StashDb,
            stash_id: stash_id.into(),
            basename: basename.into(),
            size,
            duration_ms,
            phash: None,
            title: Some("A Scene".into()),
            date: Some("2020-01-01".into()),
            studio: Some("Acme".into()),
            tags: vec!["tag-a".into()],
            performers: vec!["Performer One".into()],
        }
    }

    fn mk_video(lib: &Library, folder_id: i64, filename: &str, size: i64, duration_ms: i64) -> i64 {
        // Each row needs its own path: upsert_photo keys on path, and two
        // "duplicate copy" candidates for the same scene must still be
        // distinct rows.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let photo = Photo {
            folder_id,
            path: format!("/lib/{n}/{filename}"),
            filename: filename.into(),
            size,
            is_video: true,
            ..Default::default()
        };
        let id = lib.upsert_photo(&photo).unwrap();
        lib.lock()
            .execute(
                "INSERT INTO video_metadata(photo_id, duration_ms) VALUES(?1, ?2)",
                params![id, duration_ms],
            )
            .unwrap();
        id
    }

    fn temp_lib() -> Library {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "pichouse-stashdb-{}-{:?}.db",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::remove_file(&p);
        Library::open_at(&p).unwrap()
    }

    fn setup() -> (Library, i64) {
        let lib = temp_lib();
        let folder_id = lib
            .upsert_folder(&Folder { path: "/lib".into(), name: "lib".into(), ..Default::default() })
            .unwrap();
        (lib, folder_id)
    }

    #[test]
    fn service_migration_preserves_stashdb_history_and_candidates() {
        let (lib, folder) = setup();
        let id = mk_video(&lib, folder, "clip.mp4", 100, 10_000);
        let path = lib.lock().path().unwrap().to_owned();
        lib.lock().execute_batch("DROP TRIGGER stash_clear_candidates;
            DROP TRIGGER stash_lookup_matched;
            DROP TRIGGER stash_lookup_changed;
            DROP TABLE stash_candidates;
            DROP TABLE stash_lookups;
            ALTER TABLE stash_matches DROP COLUMN provider;
            CREATE TABLE stash_lookups(photo_id INTEGER PRIMARY KEY, checked_at INTEGER, result TEXT);
            CREATE TABLE stash_candidates(photo_id INTEGER REFERENCES stash_lookups(photo_id),
                stash_scene_id TEXT, title TEXT, studio TEXT, release_date TEXT, performers TEXT,
                tags TEXT, distance INTEGER, fingerprint_duration_ms INTEGER, scene_duration_ms INTEGER);").unwrap();
        lib.lock().execute("INSERT INTO stash_lookups VALUES(?1,123,'Matched')", [id]).unwrap();
        lib.lock().execute("INSERT INTO stash_candidates VALUES(?1,'original','Title',NULL,NULL,'[]','[]',0,10000,10000)", [id]).unwrap();
        drop(lib);
        let lib = Library::open_at(&path).unwrap();
        assert_eq!(lib.stash_lookup(id).unwrap(), Some(("Matched".to_string(), 123)));
        assert!(lib.lookup_for(Provider::FansDb, id).unwrap().is_none());
        assert!(lib.pending_stash_matches(Provider::FansDb).unwrap().is_empty());
        let pending = lib.pending_stash_matches(Provider::StashDb).unwrap();
        assert_eq!(pending[0][0].stash_match.stash_scene_id, "original");
    }

    #[test]
    fn either_service_can_replace_the_other_only_after_confirmation() {
        use Provider::{FansDb, StashDb};
        for (old, new) in [(StashDb, FansDb), (FansDb, StashDb)] {
            let (lib, folder) = setup();
            let id = mk_video(&lib, folder, "clip.mp4", 100, 10_000);
            let photo = lib.photo_by_id(id).unwrap().unwrap();
            lib.set_stash_phash(id, 42).unwrap();
            let queued = |provider, mode| !lib.lookup_queue_for(provider, &[FingerprintScope::Folder(folder)], mode, || false).unwrap().is_empty();
            assert!(lib.record_lookup_for(old, &photo, 42, LookupResult::NoMatch).unwrap());
            assert!(!queued(old, LookupMode::Normal));
            assert!(queued(new, LookupMode::Normal));
            assert!(lib.lookup_for(new, id).unwrap().is_none());
            let mut previous = scene("previous", "clip.mp4", 100, 10_000);
            previous.provider = old;
            lib.insert_stash_match(id, &previous, "stash_local", None).unwrap();
            assert!(queued(new, LookupMode::Normal));
            let choices = [StashCandidate { scene: scene("next", "clip.mp4", 100, 10_000), distance: 0, scene_ms: Some(10_000) }];
            let lookup = || lib.record_lookup_for(new, &photo, 42, LookupResult::Candidates(&choices)).unwrap();
            assert!(lookup());
            assert_eq!(lib.stash_conflicts(new).unwrap(), 1);
            let group = lib.pending_stash_matches(new).unwrap();
            let item = &group[0][0];
            assert_eq!(item.replacing, Some((old, "previous".to_string())));
            assert!(!lib.review_pending(item, true, false).unwrap());
            assert!(lib.review_pending(item, false, false).unwrap());
            assert_eq!(lib.stash_match(id).unwrap().unwrap().provider, old);
            assert_eq!(lib.lookup_for(new, id).unwrap().unwrap().0, "Rejected");
            assert_eq!(lib.lookup_for(old, id).unwrap().unwrap().0, "No match");
            assert!(queued(new, LookupMode::Retry));
            assert!(lookup());
            previous.stash_id = "changed".into();
            lib.insert_stash_match(id, &previous, "stash_local", None).unwrap();
            assert!(!lib.review_pending(item, true, true).unwrap());
            let current = lib.pending_stash_matches(new).unwrap();
            assert!(lib.review_pending(&current[0][0], true, true).unwrap());
            let active = lib.stash_match(id).unwrap().unwrap();
            assert_eq!((active.provider, active.confirmed, active.stash_scene_id.as_str()), (new, true, "next"));
            assert_eq!(lib.stash_badges(&[id]).unwrap().fans.contains(&id), new == FansDb);
            assert_eq!(lib.cached_stash_phash(id).unwrap(), Some(42));
            assert_eq!(lib.lookup_for(old, id).unwrap().unwrap().0, "No match");
            assert_eq!(lib.lookup_for(new, id).unwrap().unwrap().0, "Matched");
            assert!(lib.pending_stash_matches(new).unwrap().is_empty());
        }
    }

    #[test]
    fn local_import_queues_a_replacement_without_creating_online_history() {
        let (lib, folder) = setup();
        let id = mk_video(&lib, folder, "clip.mp4", 100, 10_000);
        let mut scenes = [scene("s", "clip.mp4", 100, 10_000), scene("f", "clip.mp4", 100, 10_000)];
        scenes[1].provider = Provider::FansDb;
        let run = || lib.import_stash_scenes(&scenes, |_, _| None, |_, _| {}).unwrap();
        assert_eq!(run().matched, 2);
        assert_eq!(run().already_matched, 2);
        assert_eq!(lib.stash_match(id).unwrap().unwrap().provider, Provider::StashDb);
        let groups = lib.pending_stash_matches(Provider::FansDb).unwrap();
        let pending = &groups[0][0];
        assert_eq!(pending.stash_match.source, "stash_local");
        assert!(!lib.review_pending(pending, true, false).unwrap());
        assert!(lib.review_pending(pending, true, true).unwrap());
        assert_eq!(lib.stash_match(id).unwrap().unwrap().provider, Provider::FansDb);
        assert!(lib.lookup_for(Provider::FansDb, id).unwrap().is_none());
        assert!(lib.stash_lookup(id).unwrap().is_none());
    }

    #[test]
    fn tied_candidates_survive_restart_and_resolve_per_video() {
        let (lib, folder) = setup();
        let path = lib.lock().path().unwrap().to_owned();
        let choices = ["second", "first"].map(|id| {
            let mut data = scene(id, "video.mp4", 100, 1_573_000);
            data.title = Some(format!("Title {id}"));
            StashCandidate { scene: data, distance: 0, scene_ms: Some(1_573_000) }
        });
        let ids = ["a.mp4", "b.mp4", "c.mp4"].map(|filename| {
            let id = mk_video(&lib, folder, filename, 100, 1_573_890);
            lib.set_stash_phash(id, 42).unwrap();
            let photo = lib.photo_by_id(id).unwrap().unwrap();
            assert!(lib.record_stash_lookup(&photo, 42, LookupResult::Candidates(&choices)).unwrap());
            assert!(!lib.record_stash_lookup(&photo, 42, LookupResult::NoMatch).unwrap());
            assert!(lib.stash_match(id).unwrap().is_none());
            id
        });
        drop(lib);
        let lib = Library::open_at(&path).unwrap();
        let groups = lib.unconfirmed_stashdb_api_matches().unwrap();
        assert_eq!(groups.len(), 3);
        for group in groups {
            assert_eq!(group.len(), 2);
            assert_eq!(group[0].photo.id, group[1].photo.id);
            assert_eq!(group[0].stash_match.stash_scene_id, "first");
            assert_eq!(group[1].stash_match.stash_scene_id, "second");
        }
        let queue = |mode| lib.stash_lookup_queue(&[FingerprintScope::Library], mode, || false).unwrap();
        assert!(queue(LookupMode::Normal).is_empty());
        assert!(queue(LookupMode::Retry).is_empty());
        assert!(!lib.review_stash_match(ids[0], "unknown", true).unwrap());
        let original = lib.stash_lookup(ids[0]).unwrap();
        assert!(lib.review_stash_match(ids[0], "second", true).unwrap());
        assert_eq!(lib.stash_lookup(ids[0]).unwrap(), original);
        let selected = lib.stash_match(ids[0]).unwrap().unwrap();
        assert!(selected.confirmed);
        assert_eq!(selected.title.as_deref(), Some("Title second"));
        assert!(!lib.review_stash_match(ids[0], "first", false).unwrap());
        assert!(lib.review_stash_match(ids[1], "first", false).unwrap());
        assert!(lib.stash_match(ids[1]).unwrap().is_none());
        assert_eq!(lib.stash_lookup(ids[1]).unwrap().unwrap().0, "Rejected");
        assert_eq!(queue(LookupMode::Retry)[0].0.id, ids[1]);
        assert!(queue(LookupMode::Normal).is_empty());
        assert_eq!(lib.unconfirmed_stashdb_api_matches().unwrap().len(), 1);
        lib.lock().execute("UPDATE photos SET size = size + 1 WHERE id = ?", [ids[2]]).unwrap();
        assert!(lib.unconfirmed_stashdb_api_matches().unwrap().is_empty());
    }

    #[test]
    fn older_pending_match_can_be_replaced_with_a_tie() {
        let (lib, folder) = setup();
        let id = mk_video(&lib, folder, "clip.mp4", 100, 10_000);
        lib.set_stash_phash(id, 42).unwrap();
        lib.insert_stash_match(id, &scene("old", "clip.mp4", 100, 20_000), "stashdb_api", Some(0)).unwrap();
        let pending = lib.unconfirmed_stashdb_api_matches().unwrap();
        let old = &pending[0][0];
        let choices = ["a", "b"].map(|name| StashCandidate {
            scene: scene(name, "clip.mp4", 100, 10_000), distance: 0, scene_ms: None,
        });
        assert_eq!(lib.recheck_stash_candidates(old, &choices).unwrap().unwrap().len(), 2);
        assert!(lib.recheck_stash_candidates(old, &[]).unwrap().is_none());
        assert!(!lib.review_stash_match(id, "old", true).unwrap());
        assert!(lib.review_stash_match(id, "b", true).unwrap());
    }

    #[test]
    fn lookup_history_controls_retries_and_resets_on_replacement() {
        let (lib, folder) = setup();
        let id = mk_video(&lib, folder, "clip.mp4", 100, 1000);
        let photo = lib.photo_by_id(id).unwrap().unwrap();
        lib.set_stash_phash(id, 42).unwrap();
        let queued = |mode| !lib.stash_lookup_queue(&[FingerprintScope::Folder(folder)], mode, || false).unwrap().is_empty();
        assert!(queued(LookupMode::Normal));
        assert!(!queued(LookupMode::Retry));
        assert!(lib.stash_lookup(id).unwrap().is_none());
        assert!(lib.record_stash_lookup(&photo, 42, LookupResult::NoMatch).unwrap());
        assert_eq!(lib.stash_lookup(id).unwrap().unwrap().0, "No match");
        assert!(!queued(LookupMode::Normal));
        assert!(queued(LookupMode::Retry));
        lib.lock().execute("UPDATE stash_lookups SET checked_at = unixepoch('now', '-29 days')", []).unwrap();
        assert!(!queued(LookupMode::Normal));
        lib.lock().execute("UPDATE stash_lookups SET checked_at = unixepoch('now', '-30 days')", []).unwrap();
        assert!(queued(LookupMode::Normal));
        assert!(lib.record_stash_lookup(&photo, 42, LookupResult::ApiError).unwrap());
        assert_eq!(lib.stash_lookup(id).unwrap().unwrap().0, "API error");
        assert!(queued(LookupMode::Normal));
        assert!(queued(LookupMode::Retry));
        let mut hit = StashCandidate { scene: scene("s1", "clip.mp4", 100, 1000), distance: 0, scene_ms: Some(45_000) };
        assert!(!lib.record_stash_lookup(&photo, 42, LookupResult::Candidates(std::slice::from_ref(&hit))).unwrap());
        hit.scene_ms = Some(1000);
        assert!(lib.record_stash_lookup(&photo, 42, LookupResult::Candidates(&[hit])).unwrap());
        let pending = lib.unconfirmed_stashdb_api_matches().unwrap();
        assert_eq!(pending[0][0].fingerprint_duration_ms, Some(1000));
        assert_eq!(pending[0][0].scene_duration_ms, Some(1000));
        let (status, at) = lib.stash_lookup(id).unwrap().unwrap();
        assert_eq!(status, "Matched");
        assert!(!queued(LookupMode::Normal));
        assert!(!queued(LookupMode::Retry));
        assert!(lib.review_stash_match(id, "s1", false).unwrap());
        assert_eq!(lib.stash_lookup(id).unwrap(), Some(("Rejected".into(), at)));
        assert!(!queued(LookupMode::Normal));
        assert!(queued(LookupMode::Retry));
        lib.lock().execute("UPDATE photos SET size = size + 1 WHERE id = ?", [id]).unwrap();
        assert!(lib.stash_lookup(id).unwrap().is_none());
        assert!(!lib.record_stash_lookup(&photo, 42, LookupResult::NoMatch).unwrap());
        assert!(queued(LookupMode::Normal));
        assert!(!queued(LookupMode::Retry));
    }

    #[test]
    fn lookup_migration_uses_only_existing_online_matches() {
        let (lib, folder) = setup();
        let local = mk_video(&lib, folder, "local.mp4", 100, 1000);
        let online = mk_video(&lib, folder, "online.mp4", 100, 1000);
        lib.insert_stash_match(local, &scene("a", "local.mp4", 100, 1000), "stash_local", None).unwrap();
        lib.insert_stash_match(online, &scene("b", "online.mp4", 100, 1000), "stashdb_api", Some(2)).unwrap();
        let path = lib.lock().path().unwrap().to_owned();
        lib.lock().execute_batch("DELETE FROM settings WHERE key='stash_lookups.v1';
            DELETE FROM stash_lookups; UPDATE stash_matches SET matched_at=12345;").unwrap();
        drop(lib);
        let lib = Library::open_at(&path).unwrap();
        assert_eq!(lib.stash_lookup(online).unwrap(), Some(("Matched".into(), 12345)));
        assert!(lib.stash_lookup(local).unwrap().is_none());
        assert!(lib.review_stash_match(online, "b", false).unwrap());
        drop(lib);
        let lib = Library::open_at(&path).unwrap();
        assert_eq!(lib.stash_lookup(online).unwrap(), Some(("Rejected".into(), 12345)));
    }

    #[test]
    fn fingerprint_queue_resumes_and_counts_matches_independently() {
        let (lib, folder) = setup();
        let a = mk_video(&lib, folder, "a.mp4", 100, 1000);
        let b = mk_video(&lib, folder, "b.mp4", 100, 1000);
        let gone = mk_video(&lib, folder, "gone.mp4", 100, 1000);
        mk_video(&lib, folder, "short.mp4", 100, 0);
        lib.lock().execute("UPDATE photos SET missing = 1 WHERE id = ?1", [gone]).unwrap();
        lib.insert_stash_match(a, &scene("s1", "a.mp4", 100, 1000), "stash_local", None).unwrap();
        lib.set_stash_phash(b, u64::MAX).unwrap();
        assert_eq!(lib.stash_fingerprint_stats().unwrap(), FingerprintStats {
            total: 3, cached: 1, matched: 1, ready: 1, no_duration: 1,
        });
        let queue = lib.videos_needing_stash_fingerprint(&[FingerprintScope::Library], || false).unwrap();
        assert_eq!(queue.len(), 1);
        let (photo, duration) = &queue[0];
        assert_eq!((photo.id, *duration), (a, 1000));
        let mut stale = photo.clone();
        stale.size += 1;
        assert!(!lib.save_stash_fingerprint(&stale, 1).unwrap());
        assert!(lib.save_stash_fingerprint(photo, 42).unwrap());
        assert!(!lib.save_stash_fingerprint(photo, 43).unwrap());
        assert_eq!(lib.cached_stash_phash(a).unwrap(), Some(42));
        assert!(lib.videos_needing_stash_fingerprint(&[FingerprintScope::Library], || false).unwrap().is_empty());
        assert_eq!(lib.stash_fingerprint_stats().unwrap().cached, 2);
    }

    #[test]
    fn repeat_import_adds_a_fingerprint_to_an_existing_scene() {
        let (lib, folder) = setup();
        let id = mk_video(&lib, folder, "a.mp4", 100, 1000);
        let scenes = [scene("existing", "a.mp4", 100, 1000)];
        let import = |stop| lib.import_stash_scenes_cancellable(
            &scenes, |_, _| None, || stop, |_, _| {},
        ).unwrap();
        assert_eq!(import(true).matched, 0);
        assert_eq!(import(false).matched, 1);
        let before = lib.stash_match(id).unwrap().unwrap();
        let files = [FileFingerprint { basename: "a.mp4".into(), size: 100, duration_ms: 1000, hash: 77 }];
        let hashes = || lib.import_stash_fingerprints(&files, || false, |_, _| {}).unwrap();
        assert_eq!(hashes().matched, 1);
        assert_eq!(import(false).already_matched, 1);
        assert_eq!(lib.cached_stash_phash(id).unwrap(), Some(77));
        assert_eq!(lib.stash_match(id).unwrap().unwrap(), before);
        assert_eq!(hashes().matched, 0);
    }

    #[test]
    fn fingerprint_import_preserves_existing_hashes_and_skips_conflicts() {
        let (lib, folder) = setup();
        let a = mk_video(&lib, folder, "a.mp4", 100, 1000);
        let b = mk_video(&lib, folder, "b.mp4", 100, 1000);
        let c = mk_video(&lib, folder, "c.mp4", 100, 1000);
        let d = mk_video(&lib, folder, "d.mp4", 100, 1000);
        mk_video(&lib, folder, "d.mp4", 100, 1000);
        lib.set_stash_phash(b, 17).unwrap();
        let file = |name: &str, hash| FileFingerprint {
            basename: name.into(), size: 100, duration_ms: 1240, hash,
        };
        let files = [file("a.mp4", u64::MAX), file("b.mp4", 42), file("c.mp4", 3),
            file("c.mp4", 4), file("d.mp4", 5), file("absent.mp4", 6)];
        let run = |cancel| lib.import_stash_fingerprints(&files, || cancel, |_, _| {}).unwrap();
        assert_eq!(run(true).matched, 0);
        assert_eq!(run(false), ImportStats {
            matched: 1, already_matched: 1, skipped_no_candidate: 1, skipped_ambiguous: 2,
        });
        assert_eq!(lib.cached_stash_phash(a).unwrap(), Some(u64::MAX));
        assert!(lib.stash_match(a).unwrap().is_none());
        assert_eq!(lib.cached_stash_phash(b).unwrap(), Some(17));
        assert_eq!(lib.cached_stash_phash(c).unwrap(), None);
        assert_eq!(lib.cached_stash_phash(d).unwrap(), None);
        assert_eq!(run(false).matched, 0);
    }

    #[test]
    fn identification_respects_selection_and_skips_all_existing_matches() {
        use FingerprintScope as Scope;
        let (lib, folder) = setup();
        let other = lib.upsert_folder(&Folder { path: "/other".into(), ..Default::default() }).unwrap();
        let cached = mk_video(&lib, folder, "cached.mp4", 100, 1000);
        let fresh = mk_video(&lib, folder, "fresh.mp4", 100, 1000);
        let local = mk_video(&lib, folder, "local.mp4", 100, 1000);
        let pending = mk_video(&lib, folder, "pending.mp4", 100, 1000);
        let outside = mk_video(&lib, other, "other.mp4", 100, 1000);
        lib.set_stash_phash(cached, 42).unwrap();
        lib.insert_stash_match(local, &scene("a", "local.mp4", 100, 1000), "stash_local", None).unwrap();
        lib.insert_stash_match(pending, &scene("b", "pending.mp4", 100, 1000), "stashdb_api", Some(2)).unwrap();
        let album = lib.create_album("Clips", 0).unwrap();
        lib.add_folder_to_album(folder, album).unwrap();
        let virtual_id = lib.create_virtual_album("Selection", 0).unwrap();
        lib.add_photos_to_virtual_album(virtual_id, &[cached, pending, outside]).unwrap();
        let ids = |scopes: &[Scope]| lib.videos_without_stash_match(scopes, || false).unwrap()
            .into_iter().map(|p| p.id).collect::<Vec<_>>();
        assert!(ids(&[]).is_empty());
        assert!(ids(&[Scope::Folder(-1)]).is_empty());
        assert_eq!(ids(&[Scope::Folder(folder)]), [cached, fresh]);
        assert_eq!(ids(&[Scope::Album(album), Scope::Folder(folder)]), [cached, fresh]);
        assert_eq!(ids(&[Scope::VirtualAlbum(virtual_id)]), [cached, outside]);
        assert_eq!(ids(&[Scope::Library]), [cached, fresh, outside]);
    }

    #[test]
    fn fingerprint_selection_limits_work_and_removes_duplicates() {
        use FingerprintScope as Scope;
        let (lib, first) = setup();
        let second = lib.upsert_folder(&Folder { path: "/lib/second".into(), ..Default::default() }).unwrap();
        let third = lib.upsert_folder(&Folder { path: "/lib/third".into(), ..Default::default() }).unwrap();
        let a = mk_video(&lib, first, "a.mp4", 100, 1000);
        let b = mk_video(&lib, second, "b.mp4", 100, 1000);
        let c = mk_video(&lib, third, "c.mp4", 100, 1000);
        let parent = lib.create_album("Parent", 0).unwrap();
        let child = lib.create_album("Child", parent).unwrap();
        lib.add_folder_to_album(first, parent).unwrap();
        lib.add_folder_to_album(second, child).unwrap();
        let virtual_id = lib.create_virtual_album("Pinned", 0).unwrap();
        lib.add_photos_to_virtual_album(virtual_id, &[a, c]).unwrap();
        let ids = |scopes: &[Scope]| lib.videos_needing_stash_fingerprint(scopes, || false).unwrap()
            .into_iter().map(|(p, _)| p.id).collect::<Vec<_>>();
        assert!(ids(&[]).is_empty());
        assert_eq!(ids(&[Scope::Folder(first)]), [a]);
        assert_eq!(ids(&[Scope::Album(child)]), [b]);
        assert_eq!(ids(&[Scope::Album(parent), Scope::Folder(second)]), [a, b]);
        assert_eq!(ids(&[Scope::VirtualAlbum(virtual_id)]), [a, c]);
        assert_eq!(ids(&[Scope::UnassignedDirectory("/lib".into())]), [c]);
        assert!(lib.videos_needing_stash_fingerprint(&[Scope::Library], || true).unwrap().is_empty());
        lib.insert_stash_match(a, &scene("s1", "a.mp4", 100, 1000), "stash_local", None).unwrap();
        assert_eq!(ids(&[Scope::Folder(first), Scope::Album(parent), Scope::Folder(third)]), [b, c, a]);
        assert_eq!(ids(&[Scope::Library]), [b, c, a]);
        lib.set_stash_phash(a, 42).unwrap();
        assert_eq!(ids(&[Scope::Album(parent)]), [b]);
    }

    #[test]
    fn filename_lookup_follows_video_availability() {
        let (lib, folder) = setup();
        let id = mk_video(&lib, folder, "a.mp4", 1000, 10_000);
        let find = || lib.videos_by_filename_size_duration("a.mp4", 1000, 10_000).unwrap();
        assert_eq!(find()[0].id, id);
        lib.set_photo_missing(id, true).unwrap();
        assert!(find().is_empty());
        lib.set_photo_missing(id, false).unwrap();
        assert_eq!(find()[0].id, id);
    }

    #[test]
    fn unique_candidate_matches_directly() {
        let (lib, folder_id) = setup();
        let pid = mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        let stats = lib
            .import_stash_scenes(&[scene("s1", "a.mp4", 1000, 10_000)], |_, _| None, |_, _| {})
            .unwrap();
        assert_eq!(stats, ImportStats { matched: 1, already_matched: 0, skipped_no_candidate: 0, skipped_ambiguous: 0 });
        let m = lib.stash_match(pid).unwrap().unwrap();
        assert_eq!(m.stash_scene_id, "s1");
        assert_eq!(m.source, "stash_local");
        assert_eq!(m.distance, None);
        assert_eq!(m.tags, vec!["tag-a".to_string()]);
    }

    #[test]
    fn one_scene_can_identify_two_files() {
        let (lib, folder) = setup();
        let a = mk_video(&lib, folder, "a.mp4", 1000, 10_000);
        let b = mk_video(&lib, folder, "b.mp4", 1000, 10_000);
        let scenes = [scene("s1", "a.mp4", 1000, 10_000), scene("s1", "b.mp4", 1000, 10_000)];
        let import = || lib.import_stash_scenes(&scenes, |_, _| None, |_, _| {}).unwrap();
        assert_eq!(import().matched, 2);
        assert_eq!(import().already_matched, 2);
        lib.lock().execute("UPDATE photos SET size = size + 1 WHERE id = ?1", [a]).unwrap();
        assert!(lib.stash_match(a).unwrap().is_none());
        assert!(lib.stash_match(b).unwrap().is_some());
    }

    #[test]
    fn equal_distances_do_not_confirm_a_local_match() {
        let (lib, folder) = setup();
        for _ in 0..2 {
            mk_video(&lib, folder, "a.mp4", 1000, 10_000);
        }
        let mut s = scene("s1", "a.mp4", 1000, 10_000);
        s.phash = Some(1);
        let stats = lib.import_stash_scenes(&[s], |_, _| Some(1), |_, _| {}).unwrap();
        assert_eq!(stats.skipped_ambiguous, 1);
        assert_eq!(stats.matched, 0);
    }

    #[test]
    fn rerun_skips_a_scene_already_matched() {
        let (lib, folder_id) = setup();
        mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        let scenes = [scene("s1", "a.mp4", 1000, 10_000)];
        let first = lib.import_stash_scenes(&scenes, |_, _| None, |_, _| {}).unwrap();
        assert_eq!(
            first,
            ImportStats { matched: 1, already_matched: 0, skipped_no_candidate: 0, skipped_ambiguous: 0 }
        );
        // The second run must recognize the scene is already recorded and
        // skip straight past it, instead of redoing the candidate lookup.
        let second = lib.import_stash_scenes(&scenes, |_, _| None, |_, _| {}).unwrap();
        assert_eq!(
            second,
            ImportStats { matched: 0, already_matched: 1, skipped_no_candidate: 0, skipped_ambiguous: 0 }
        );
    }

    #[test]
    fn no_candidate_is_skipped() {
        let (lib, _) = setup();
        let stats = lib
            .import_stash_scenes(&[scene("s1", "missing.mp4", 1000, 10_000)], |_, _| None, |_, _| {})
            .unwrap();
        assert_eq!(stats, ImportStats { matched: 0, already_matched: 0, skipped_no_candidate: 1, skipped_ambiguous: 0 });
    }

    #[test]
    fn ambiguous_candidates_resolve_by_phash_distance() {
        let (lib, folder_id) = setup();
        let close = mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        let far = mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        // Two candidates share the same folder's photo_id ordering; pick
        // them apart by phash distance instead of relying on row order.
        let mut s = scene("s1", "a.mp4", 1000, 10_000);
        s.phash = Some(0);
        let stats = lib
            .import_stash_scenes(
                &[s],
                move |_, p| Some(if p.id == close { 0 } else { u64::MAX }),
                |_, _| {},
            )
            .unwrap();
        assert_eq!(stats, ImportStats { matched: 1, already_matched: 0, skipped_no_candidate: 0, skipped_ambiguous: 0 });
        assert!(lib.stash_match(close).unwrap().is_some());
        assert!(lib.stash_match(far).unwrap().is_none());
    }

    #[test]
    fn ambiguous_candidates_with_no_clear_winner_are_skipped() {
        let (lib, folder_id) = setup();
        mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        let mut s = scene("s1", "a.mp4", 1000, 10_000);
        s.phash = Some(0);
        // Every candidate is far from the scene's phash: no winner.
        let stats = lib
            .import_stash_scenes(&[s], |_, _| Some(u64::MAX), |_, _| {})
            .unwrap();
        assert_eq!(stats, ImportStats { matched: 0, already_matched: 0, skipped_no_candidate: 0, skipped_ambiguous: 1 });
    }

    #[test]
    fn progress_is_reported_once_per_scene() {
        let (lib, folder_id) = setup();
        mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        let scenes =
            [scene("s1", "a.mp4", 1000, 10_000), scene("s2", "missing.mp4", 1000, 10_000)];
        let seen = std::cell::RefCell::new(Vec::new());
        lib.import_stash_scenes(&scenes, |_, _| None, |done, total| seen.borrow_mut().push((done, total)))
            .unwrap();
        assert_eq!(seen.into_inner(), vec![(1, 2), (2, 2)]);
    }

    #[test]
    fn stash_match_round_trips_through_insert_and_query() {
        let (lib, folder_id) = setup();
        let pid = mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        assert!(lib.stash_match(pid).unwrap().is_none());
        lib.insert_stash_match(pid, &scene("s1", "a.mp4", 1000, 10_000), "stashdb_api", Some(3))
            .unwrap();
        let m = lib.stash_match(pid).unwrap().unwrap();
        assert_eq!(m.stash_scene_id, "s1");
        assert_eq!(m.source, "stashdb_api");
        assert_eq!(m.distance, Some(3));
        assert_eq!(m.performers, vec!["Performer One".to_string()]);
        assert!(!m.confirmed, "an API match starts out unconfirmed");
    }

    #[test]
    fn local_matches_start_out_confirmed() {
        let (lib, folder_id) = setup();
        let pid = mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        lib.insert_stash_match(pid, &scene("s1", "a.mp4", 1000, 10_000), "stash_local", None)
            .unwrap();
        assert!(lib.stash_match(pid).unwrap().unwrap().confirmed);
    }

    #[test]
    fn review_queue_lists_only_unconfirmed_api_matches() {
        let (lib, folder_id) = setup();
        let api_pid = mk_video(&lib, folder_id, "api.mp4", 1000, 10_000);
        let local_pid = mk_video(&lib, folder_id, "local.mp4", 1000, 10_000);
        lib.insert_stash_match(api_pid, &scene("s1", "api.mp4", 1000, 10_000), "stashdb_api", Some(2))
            .unwrap();
        lib.insert_stash_match(local_pid, &scene("s2", "local.mp4", 1000, 10_000), "stash_local", None)
            .unwrap();

        let pending = lib.unconfirmed_stashdb_api_matches().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0][0].photo.id, api_pid);

        assert_eq!(pending[0][0].duration_ms, Some(10_000));
        assert!(!lib.review_stash_match(api_pid, "other", false).unwrap());
        assert!(lib.review_stash_match(api_pid, "s1", true).unwrap());
        assert!(!lib.review_stash_match(api_pid, "s1", false).unwrap());
        assert!(lib.unconfirmed_stashdb_api_matches().unwrap().is_empty());
        assert!(lib.stash_match(api_pid).unwrap().unwrap().confirmed);
    }

    #[test]
    fn rejecting_a_match_deletes_it() {
        let (lib, folder_id) = setup();
        let pid = mk_video(&lib, folder_id, "a.mp4", 1000, 10_000);
        lib.insert_stash_match(pid, &scene("s1", "a.mp4", 1000, 10_000), "stashdb_api", Some(2))
            .unwrap();
        assert!(lib.review_stash_match(pid, "s1", false).unwrap());
        assert!(lib.stash_match(pid).unwrap().is_none());
    }
}
