//! Read-only reader for a Stash ("stashapp") SQLite library file.
//!
//! Stash already scraped scene metadata from stashdb.org for the videos it
//! identified, and stores the result in its own SQLite file. This module
//! reads that file so pichouse can backfill from already-correct data
//! instead of re-identifying everything. See issue #39 on the "Stash
//! metadata backfill" Gitea milestone for the schema notes this follows.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, Result};

/// The stashdb.org stash-box endpoint. A scene identified against a
/// different stash-box site (for example fansdb.cc) is out of scope for
/// this milestone, and is not returned.
const STASHDB_ENDPOINT: &str = "https://stashdb.org/graphql";

pub struct FileFingerprint {
    pub basename: String,
    pub size: i64,
    pub duration_ms: i64,
    pub hash: u64,
}

/// Read file fingerprints even when Stash has no scene ID for the file.
pub fn read_file_fingerprints(path: &Path) -> Result<Vec<FileFingerprint>> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT f.basename, f.size, v.duration, ff.fingerprint
         FROM files_fingerprints ff JOIN files f ON f.id = ff.file_id
         JOIN video_files v ON v.file_id = f.id
         WHERE ff.type = 'phash' AND typeof(ff.fingerprint) = 'integer' AND ff.fingerprint <> 0
         AND f.size > 0 AND v.duration > 0 AND f.basename <> ''",
    )?;
    let rows = stmt.query_map([], |r| Ok(FileFingerprint {
        basename: r.get(0)?,
        size: r.get(1)?,
        duration_ms: (r.get::<_, f64>(2)? * 1000.0).round() as i64,
        hash: r.get::<_, i64>(3)? as u64,
    }))?;
    rows.collect()
}

/// One Stash scene that Stash already matched to a stashdb.org stash-box
/// scene, with its primary video file's identifying facts and the scraped
/// metadata.
#[derive(Debug, Default, PartialEq)]
pub struct StashScene {
    pub stash_id: String,
    pub basename: String,
    pub size: i64,
    pub duration_ms: i64,
    /// Stash's own perceptual video hash for the primary file, when it has
    /// computed one. `None` means Stash never fingerprinted this file.
    pub phash: Option<u64>,
    pub title: Option<String>,
    pub date: Option<String>,
    pub studio: Option<String>,
    pub tags: Vec<String>,
    pub performers: Vec<String>,
}

/// Read every scene Stash already matched to a stashdb.org stash-box scene
/// (a row in `scene_stash_ids` with that endpoint), with its primary file's
/// basename, size, and duration, Stash's own `phash` fingerprint for that
/// file when present, and the scene's title, date, studio, tags and
/// performers.
///
/// Opens `path` read-only. Never writes to it: Stash stays in active use
/// elsewhere until the migration this reads for is done.
pub fn read_identified_scenes(path: &Path) -> Result<Vec<StashScene>> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;

    let tags = tags_by_scene(&conn)?;
    let performers = performers_by_scene(&conn)?;
    let phashes = phashes_by_scene(&conn)?;

    let mut stmt = conn.prepare(
        "SELECT s.id, ssi.stash_id, f.basename, f.size, vf.duration, \
                s.title, s.date, st.name \
         FROM scenes s \
         JOIN scenes_files sf ON sf.scene_id = s.id AND sf.\"primary\" = 1 \
         JOIN files f ON f.id = sf.file_id \
         JOIN video_files vf ON vf.file_id = f.id \
         JOIN scene_stash_ids ssi ON ssi.scene_id = s.id AND ssi.endpoint = ?1 \
         LEFT JOIN studios st ON st.id = s.studio_id",
    )?;
    let rows = stmt.query_map([STASHDB_ENDPOINT], |r| {
        let id: i64 = r.get(0)?;
        let duration_s: f64 = r.get(4)?;
        Ok((
            id,
            StashScene {
                stash_id: r.get(1)?,
                basename: r.get(2)?,
                size: r.get(3)?,
                duration_ms: (duration_s * 1000.0).round() as i64,
                phash: None,
                title: r.get(5)?,
                date: r.get(6)?,
                studio: r.get(7)?,
                tags: Vec::new(),
                performers: Vec::new(),
            },
        ))
    })?;

    let mut scenes = Vec::new();
    for row in rows {
        let (id, mut scene) = row?;
        scene.phash = phashes.get(&id).copied();
        scene.tags = tags.get(&id).cloned().unwrap_or_default();
        scene.performers = performers.get(&id).cloned().unwrap_or_default();
        scenes.push(scene);
    }
    Ok(scenes)
}

fn tags_by_scene(conn: &Connection) -> Result<HashMap<i64, Vec<String>>> {
    group_names(conn, "scenes_tags", "tag_id", "tags")
}

fn performers_by_scene(conn: &Connection) -> Result<HashMap<i64, Vec<String>>> {
    group_names(conn, "performers_scenes", "performer_id", "performers")
}

/// Read `(scene_id, name)` pairs from a scene/entity join table and its name
/// table, grouped by scene id. Shared by tags and performers, whose join
/// tables have the same two-column shape.
fn group_names(
    conn: &Connection,
    join_table: &str,
    entity_id_col: &str,
    name_table: &str,
) -> Result<HashMap<i64, Vec<String>>> {
    let sql = format!(
        "SELECT j.scene_id, n.name FROM {join_table} j \
         JOIN {name_table} n ON n.id = j.{entity_id_col}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    let mut map: HashMap<i64, Vec<String>> = HashMap::new();
    for row in rows {
        let (scene_id, name) = row?;
        map.entry(scene_id).or_default().push(name);
    }
    Ok(map)
}

/// The primary file's `phash` fingerprint per scene, read as the native
/// SQLite `INTEGER` Stash stores it as (a bit-cast `u64`), not decoded as
/// bytes. A scene with no `phash` row for its primary file has no entry.
fn phashes_by_scene(conn: &Connection) -> Result<HashMap<i64, u64>> {
    let mut stmt = conn.prepare(
        "SELECT sf.scene_id, ff.fingerprint FROM scenes_files sf \
         JOIN files_fingerprints ff ON ff.file_id = sf.file_id AND ff.type = 'phash' \
         WHERE sf.\"primary\" = 1",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64)))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal subset of Stash's schema, matching only the columns
    /// `read_identified_scenes` actually queries.
    fn create_schema(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE scenes(id INTEGER PRIMARY KEY, title TEXT, date TEXT, studio_id INTEGER);
             CREATE TABLE studios(id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE files(id INTEGER PRIMARY KEY, basename TEXT, size INTEGER);
             CREATE TABLE video_files(file_id INTEGER PRIMARY KEY, duration REAL);
             CREATE TABLE scenes_files(scene_id INTEGER, file_id INTEGER, \"primary\" INTEGER);
             CREATE TABLE files_fingerprints(file_id INTEGER, type TEXT, fingerprint);
             CREATE TABLE scene_stash_ids(scene_id INTEGER, endpoint TEXT, stash_id TEXT);
             CREATE TABLE tags(id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE scenes_tags(scene_id INTEGER, tag_id INTEGER);
             CREATE TABLE performers(id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE performers_scenes(scene_id INTEGER, performer_id INTEGER);",
        )
        .unwrap();
    }

    #[test]
    fn reads_only_scenes_identified_against_stashdb_org() {
        let path = std::env::temp_dir()
            .join(format!("pichouse-stashapp-db-test-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);

        {
            let conn = Connection::open(&path).unwrap();
            create_schema(&conn);
            conn.execute_batch(
                "INSERT INTO studios VALUES(1, 'Acme Films');
                 INSERT INTO scenes VALUES(1, 'A Scene', '2020-01-01', 1);
                 INSERT INTO scenes VALUES(2, 'No Stash Id', NULL, NULL);
                 INSERT INTO scenes VALUES(3, 'Wrong Endpoint', NULL, NULL);
                 INSERT INTO files VALUES(10, 'a.mp4', 1000);
                 INSERT INTO files VALUES(20, 'b.mp4', 2000);
                 INSERT INTO files VALUES(30, 'c.mp4', 3000);
                 INSERT INTO video_files VALUES(10, 12.5);
                 INSERT INTO video_files VALUES(20, 30.0);
                 INSERT INTO video_files VALUES(30, 40.0);
                 INSERT INTO scenes_files VALUES(1, 10, 1);
                 INSERT INTO scenes_files VALUES(2, 20, 1);
                 INSERT INTO scenes_files VALUES(3, 30, 1);
                 INSERT INTO files_fingerprints VALUES(10, 'phash', -42);
                 INSERT INTO files_fingerprints VALUES(20, 'phash', -17);
                 INSERT INTO files_fingerprints VALUES(30, 'phash', 0);
                 INSERT INTO files_fingerprints VALUES(10, 'md5', 'deadbeef');
                 INSERT INTO scene_stash_ids VALUES(1, 'https://stashdb.org/graphql', 'stash-1');
                 INSERT INTO scene_stash_ids VALUES(3, 'https://fansdb.cc/graphql', 'fans-1');
                 INSERT INTO tags VALUES(100, 'tag-a');
                 INSERT INTO tags VALUES(101, 'tag-b');
                 INSERT INTO scenes_tags VALUES(1, 100);
                 INSERT INTO scenes_tags VALUES(1, 101);
                 INSERT INTO performers VALUES(200, 'Performer One');
                 INSERT INTO performers_scenes VALUES(1, 200);",
            )
            .unwrap();
        }

        let mut scenes = read_identified_scenes(&path).unwrap();
        let files = read_file_fingerprints(&path).unwrap();
        assert_eq!(files.len(), 2);
        let b = files.iter().find(|f| f.basename == "b.mp4").unwrap();
        assert_eq!((b.hash, b.size, b.duration_ms), ((-17i64) as u64, 2000, 30_000));
        let _ = std::fs::remove_file(&path);

        // Scene 2 (no scene_stash_ids row) and scene 3 (fansdb.cc, not
        // stashdb.org) are both excluded.
        assert_eq!(scenes.len(), 1);
        let scene = scenes.remove(0);
        assert_eq!(scene.stash_id, "stash-1");
        assert_eq!(scene.basename, "a.mp4");
        assert_eq!(scene.size, 1000);
        assert_eq!(scene.duration_ms, 12_500);
        assert_eq!(scene.phash, Some(-42i64 as u64));
        assert_eq!(scene.title.as_deref(), Some("A Scene"));
        assert_eq!(scene.date.as_deref(), Some("2020-01-01"));
        assert_eq!(scene.studio.as_deref(), Some("Acme Films"));
        let mut tags = scene.tags.clone();
        tags.sort();
        assert_eq!(tags, vec!["tag-a".to_string(), "tag-b".to_string()]);
        assert_eq!(scene.performers, vec!["Performer One".to_string()]);
    }
}
