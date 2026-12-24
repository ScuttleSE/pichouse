//! Virtual album CRUD, manual membership, rules, and live membership queries.
//!
//! A virtual album groups individual *photos* drawn from anywhere in the
//! library. Membership is computed at view time: rule-matched photos (built
//! from the album's structured rules) unioned with manually pinned photos, less
//! any manual exclusions.

use rusqlite::{params, OptionalExtension};

use crate::model::{Photo, RuleField, RuleGroup, RuleMatch, RuleOp, VirtualAlbum, VirtualRule};

use super::library::map_photo;
use super::{Library, Result};

/// The 16-column photo projection, in schema order, matching `map_photo`.
const PHOTO_COLS: &str = "id, folder_id, path, filename, size, mod_time, taken_at, \
     width, height, hash, thumb_ready, orientation, ai_status, scan_state, missing, added_at, phash, skip_face_scan, media_type";

impl Library {
    /// Insert a new virtual album. `parent_id` of 0 creates a top-level album.
    pub fn create_virtual_album(&self, name: &str, parent_id: i64) -> Result<i64> {
        let conn = self.lock();
        let pos: i64 = if parent_id == 0 {
            conn.query_row(
                "SELECT COALESCE(MAX(position), -1) FROM virtual_albums WHERE parent_id IS NULL",
                [],
                |r| r.get(0),
            )?
        } else {
            conn.query_row(
                "SELECT COALESCE(MAX(position), -1) FROM virtual_albums WHERE parent_id = ?1",
                params![parent_id],
                |r| r.get(0),
            )?
        };
        let parent: Option<i64> = if parent_id == 0 {
            None
        } else {
            Some(parent_id)
        };
        conn.execute(
            "INSERT INTO virtual_albums(name, parent_id, position) VALUES(?1, ?2, ?3)",
            params![name, parent, pos + 1],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Change a virtual album's display name.
    pub fn rename_virtual_album(&self, id: i64, name: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE virtual_albums SET name = ?1 WHERE id = ?2",
            params![name, id],
        )?;
        Ok(())
    }

    /// Remove a virtual album. Sub-albums, membership, and rules cascade.
    pub fn delete_virtual_album(&self, id: i64) -> Result<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM virtual_albums WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Re-parent a virtual album. `parent_id` of 0 makes it top-level. Refuses
    /// to create a cycle (making an album a descendant of itself).
    pub fn set_virtual_album_parent(&self, id: i64, parent_id: i64) -> Result<()> {
        if id == parent_id {
            return Ok(());
        }
        let conn = self.lock();
        let mut cur = parent_id;
        while cur != 0 {
            if cur == id {
                return Ok(()); // would create a cycle; ignore
            }
            let next: Option<i64> = conn
                .query_row(
                    "SELECT parent_id FROM virtual_albums WHERE id = ?1",
                    params![cur],
                    |r| r.get(0),
                )
                .optional()?
                .flatten();
            cur = next.unwrap_or(0);
        }
        let parent: Option<i64> = if parent_id == 0 {
            None
        } else {
            Some(parent_id)
        };
        conn.execute(
            "UPDATE virtual_albums SET parent_id = ?1 WHERE id = ?2",
            params![parent, id],
        )?;
        Ok(())
    }

    /// All virtual albums ordered by position then name.
    pub fn virtual_albums(&self) -> Result<Vec<VirtualAlbum>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, COALESCE(parent_id, 0), position, rule_match
             FROM virtual_albums ORDER BY position ASC, name ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(VirtualAlbum {
                id: r.get(0)?,
                name: r.get(1)?,
                parent_id: r.get(2)?,
                position: r.get(3)?,
                rule_match: RuleMatch::from_i64(r.get::<_, i64>(4)?),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Pin photos into a virtual album (manual membership). Any existing
    /// exclusion for the same photo is replaced by a pin.
    pub fn add_photos_to_virtual_album(&self, album_id: i64, photo_ids: &[i64]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        for &pid in photo_ids {
            let pos: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position), -1) FROM virtual_album_photos WHERE album_id = ?1",
                params![album_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "INSERT INTO virtual_album_photos(album_id, photo_id, position, kind)
                 VALUES(?1, ?2, ?3, 0)
                 ON CONFLICT(album_id, photo_id) DO UPDATE SET kind = 0",
                params![album_id, pid, pos + 1],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove photos from a virtual album. A pinned photo is unpinned. A
    /// rule-matched photo is excluded (kind = 1) so it stays hidden.
    pub fn remove_photos_from_virtual_album(&self, album_id: i64, photo_ids: &[i64]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let has_rules: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM virtual_album_rules WHERE album_id = ?1)",
            params![album_id],
            |r| r.get::<_, i64>(0),
        )? != 0;
        for &pid in photo_ids {
            // Drop any existing pin first.
            tx.execute(
                "DELETE FROM virtual_album_photos WHERE album_id = ?1 AND photo_id = ?2",
                params![album_id, pid],
            )?;
            // If the album has rules, record an exclusion so a rule match stays
            // hidden. With no rules there is nothing to exclude.
            if has_rules {
                tx.execute(
                    "INSERT INTO virtual_album_photos(album_id, photo_id, position, kind)
                     VALUES(?1, ?2, 0, 1)",
                    params![album_id, pid],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// The top-level (ungrouped) rules of a virtual album, in id order.
    pub fn virtual_album_rules(&self, album_id: i64) -> Result<Vec<VirtualRule>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id, album_id, field, op, value
             FROM virtual_album_rules WHERE album_id = ?1 AND group_id IS NULL ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![album_id], map_rule)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The rule groups of a virtual album (each with its own member rules and
    /// AND/OR mode), in id order.
    pub fn virtual_album_rule_groups(&self, album_id: i64) -> Result<Vec<RuleGroup>> {
        let conn = self.read_lock();
        let mut gstmt = conn.prepare(
            "SELECT id, rule_match FROM virtual_album_rule_groups
             WHERE album_id = ?1 ORDER BY id ASC",
        )?;
        let group_rows: Vec<(i64, i64)> = gstmt
            .query_map(params![album_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut rstmt = conn.prepare(
            "SELECT id, album_id, field, op, value
             FROM virtual_album_rules WHERE group_id = ?1 ORDER BY id ASC",
        )?;
        let mut groups = Vec::with_capacity(group_rows.len());
        for (gid, rule_match) in group_rows {
            let rules = rstmt
                .query_map(params![gid], map_rule)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            groups.push(RuleGroup {
                id: gid,
                rule_match: RuleMatch::from_i64(rule_match),
                rules,
            });
        }
        Ok(groups)
    }

    /// Replace all rules of a virtual album and set its match mode. Passing an
    /// empty slice makes the album purely manual. The album's rule groups (if
    /// any) are left untouched — use [`Library::set_virtual_album_rules_grouped`]
    /// to replace both together.
    pub fn set_virtual_album_rules(
        &self,
        album_id: i64,
        rule_match: RuleMatch,
        rules: &[VirtualRule],
    ) -> Result<()> {
        self.set_virtual_album_rules_grouped(album_id, rule_match, rules, &[])
    }

    /// Replace all top-level rules AND rule groups of a virtual album, and set
    /// its top-level match mode, in one transaction. Each group combines its
    /// own rules by its own AND/OR mode and counts as a single term in the
    /// album's top-level match; groups do not nest.
    pub fn set_virtual_album_rules_grouped(
        &self,
        album_id: i64,
        rule_match: RuleMatch,
        rules: &[VirtualRule],
        groups: &[RuleGroup],
    ) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE virtual_albums SET rule_match = ?1 WHERE id = ?2",
            params![rule_match.as_i64(), album_id],
        )?;
        // Deleting groups first cascades away their member rules; the second
        // delete then clears whatever top-level rules remain.
        tx.execute(
            "DELETE FROM virtual_album_rule_groups WHERE album_id = ?1",
            params![album_id],
        )?;
        tx.execute(
            "DELETE FROM virtual_album_rules WHERE album_id = ?1",
            params![album_id],
        )?;
        for group in groups {
            tx.execute(
                "INSERT INTO virtual_album_rule_groups(album_id, rule_match) VALUES(?1, ?2)",
                params![album_id, group.rule_match.as_i64()],
            )?;
            let gid = tx.last_insert_rowid();
            for rule in &group.rules {
                tx.execute(
                    "INSERT INTO virtual_album_rules(album_id, group_id, field, op, value)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![
                        album_id,
                        gid,
                        rule.field.as_str(),
                        rule.op.as_str(),
                        rule.value
                    ],
                )?;
            }
        }
        for rule in rules {
            tx.execute(
                "INSERT INTO virtual_album_rules(album_id, field, op, value)
                 VALUES(?1, ?2, ?3, ?4)",
                params![album_id, rule.field.as_str(), rule.op.as_str(), rule.value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// All photos in a virtual album: rule-matched photos combined per the
    /// album's match mode, unioned with pins, minus exclusions. Ordered by taken
    /// date then filename.
    pub fn photos_in_virtual_album(&self, album_id: i64) -> Result<Vec<Photo>> {
        let (member_sql, params) = self.virtual_album_member_sql(album_id)?;
        let sql = format!(
            "SELECT {PHOTO_COLS} FROM photos WHERE id IN ({member_sql})
             ORDER BY taken_at ASC, filename ASC"
        );
        let conn = self.read_lock();
        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(param_refs.as_slice(), map_photo)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The number of photos in a virtual album (for sidebar counts). SQL
    /// counts the members. It does not load or sort the photo rows.
    pub fn virtual_album_photo_count(&self, album_id: i64) -> Result<i64> {
        let (member_sql, params) = self.virtual_album_member_sql(album_id)?;
        let sql = format!("SELECT COUNT(*) FROM photos WHERE id IN ({member_sql})");
        let conn = self.read_lock();
        let param_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|b| b.as_ref()).collect();
        let n: i64 = conn.query_row(&sql, param_refs.as_slice(), |r| r.get(0))?;
        Ok(n)
    }

    /// The member-id SQL of a virtual album and its bound values.
    pub(super) fn virtual_album_member_sql(
        &self,
        album_id: i64,
    ) -> Result<(String, Vec<Box<dyn rusqlite::ToSql>>)> {
        let rule_match = {
            let conn = self.read_lock();
            let m: Option<i64> = conn
                .query_row(
                    "SELECT rule_match FROM virtual_albums WHERE id = ?1",
                    params![album_id],
                    |r| r.get(0),
                )
                .optional()?;
            RuleMatch::from_i64(m.unwrap_or(RuleMatch::Or.as_i64()))
        };
        let rules = self.virtual_album_rules(album_id)?;
        let groups = self.virtual_album_rule_groups(album_id)?;
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
        let sql = build_membership_sql(album_id, rule_match, &rules, &groups, &mut params);
        Ok((sql, params))
    }
}

/// Build the inner SQL that yields the set of member photo ids for an album,
/// pushing bound values onto `params`. The result is a comma-free `SELECT`
/// suitable for `id IN ( ... )`.
fn build_membership_sql(
    album_id: i64,
    rule_match: RuleMatch,
    rules: &[VirtualRule],
    groups: &[RuleGroup],
    params: &mut Vec<Box<dyn rusqlite::ToSql>>,
) -> String {
    // Rule matches: each top-level rule is one term; each non-empty group is
    // one parenthesized term combining its own rules by its own match mode.
    let mut clauses = rule_clauses(rule_match, rules, params);
    for group in groups {
        if group.rules.is_empty() {
            continue;
        }
        let sub = rule_clauses(group.rule_match, &group.rules, params);
        let sub_joiner = match group.rule_match {
            RuleMatch::And => " AND ",
            RuleMatch::Or => " OR ",
        };
        clauses.push(format!("({})", sub.join(sub_joiner)));
    }
    let rule_select = if clauses.is_empty() {
        None
    } else {
        let joiner = match rule_match {
            RuleMatch::And => " AND ",
            RuleMatch::Or => " OR ",
        };
        Some(format!(
            "SELECT id FROM photos WHERE ({})",
            clauses.join(joiner)
        ))
    };

    // Pins.
    params.push(Box::new(album_id));
    let pins = "SELECT photo_id AS id FROM virtual_album_photos WHERE album_id = ? AND kind = 0";

    // Combine rule matches with pins.
    let included = match rule_select {
        Some(rs) => format!("{rs} UNION {pins}"),
        None => pins.to_string(),
    };

    // Exclusions.
    params.push(Box::new(album_id));
    let exclusions = "SELECT photo_id FROM virtual_album_photos WHERE album_id = ? AND kind = 1";

    format!("SELECT id FROM ({included}) EXCEPT {exclusions}")
}

fn rule_clauses(
    mode: RuleMatch,
    rules: &[VirtualRule],
    params: &mut Vec<Box<dyn rusqlite::ToSql>>,
) -> Vec<String> {
    // Combine exclusions only within the same AND group.
    let excludes = |field| rules.iter().any(|r| r.field == field && r.value == "No");
    let combine = matches!(mode, RuleMatch::And)
        && excludes(RuleField::StashMatched)
        && excludes(RuleField::FansMatched);
    let mut clauses = Vec::new();
    for rule in rules {
        if combine
            && rule.value == "No"
            && matches!(rule.field, RuleField::StashMatched | RuleField::FansMatched)
        {
            continue;
        }
        clauses.push(rule_clause(rule, params));
    }
    if combine {
        clauses.push(
            "NOT EXISTS (SELECT 1 FROM stash_matches WHERE photo_id = photos.id AND provider IN (0, 1))"
                .into(),
        );
    }
    clauses
}

/// Map one row of `virtual_album_rules` (`id, album_id, field, op, value`) to
/// a `VirtualRule`.
fn map_rule(r: &rusqlite::Row) -> rusqlite::Result<VirtualRule> {
    Ok(VirtualRule {
        id: r.get(0)?,
        album_id: r.get(1)?,
        field: RuleField::from_str(&r.get::<_, String>(2)?),
        op: RuleOp::from_str(&r.get::<_, String>(3)?),
        value: r.get(4)?,
    })
}

/// Build one rule's SQL predicate over the `photos` table, pushing bound values.
fn rule_clause(rule: &VirtualRule, params: &mut Vec<Box<dyn rusqlite::ToSql>>) -> String {
    match rule.field {
        RuleField::MediaType => match rule.value.as_str() {
            "Video" => "media_type = 1".into(),
            "Photo" => "media_type = 0".into(),
            _ => "0".into(),
        },
        RuleField::DurationMin
        | RuleField::DurationMax
        | RuleField::Resolution
        | RuleField::VideoCodec => {
            let condition = match rule.field {
                RuleField::DurationMin | RuleField::DurationMax => {
                    let Some(ms) = rule.value.parse::<i64>().ok().filter(|ms| *ms >= 0) else {
                        return "0".into();
                    };
                    params.push(Box::new(ms));
                    if rule.field == RuleField::DurationMin {
                        "duration_ms >= ?"
                    } else {
                        "duration_ms >= 0 AND duration_ms <= ?"
                    }
                }
                RuleField::Resolution => {
                    params.push(Box::new(rule.value.clone()));
                    "width > 0 AND height > 0 AND (CASE WHEN rotation_cw IN (90,270) THEN height || 'x' || width ELSE width || 'x' || height END) = ?"
                }
                RuleField::VideoCodec => {
                    params.push(Box::new(rule.value.clone()));
                    "video_codec = ? COLLATE NOCASE"
                }
                _ => unreachable!(),
            };
            format!("(media_type=1 AND id IN (SELECT photo_id FROM video_metadata WHERE failed=0 AND {condition}))")
        }
        RuleField::Tag => {
            params.push(Box::new(rule.value.clone()));
            "id IN (SELECT pt.photo_id FROM photo_tags pt JOIN tags t ON t.id = pt.tag_id \
             WHERE t.name = ? COLLATE NOCASE)"
                .to_string()
        }
        RuleField::DateFrom | RuleField::DateTo => {
            let ts: i64 = rule.value.parse().unwrap_or(0);
            params.push(Box::new(ts));
            let op = if matches!(rule.field, RuleField::DateFrom) {
                ">="
            } else {
                "<="
            };
            // Use the file date only for videos without a capture date.
            format!(
                "(CASE WHEN media_type = 1 AND taken_at = 0 THEN NULLIF(mod_time, 0) \
                     ELSE taken_at END) {op} ?"
            )
        }
        RuleField::Filename => {
            params.push(Box::new(format!("%{}%", rule.value)));
            "filename LIKE ? COLLATE NOCASE".to_string()
        }
        RuleField::Path => {
            params.push(Box::new(format!("%{}%", rule.value)));
            "path LIKE ? COLLATE NOCASE".to_string()
        }
        RuleField::Folder => {
            let fid: i64 = rule.value.parse().unwrap_or(0);
            params.push(Box::new(fid));
            "folder_id = ?".to_string()
        }
        RuleField::Person => {
            params.push(Box::new(rule.value.clone()));
            "id IN (SELECT f.photo_id FROM faces f JOIN persons p ON p.id = f.person_id \
             WHERE p.name = ? COLLATE NOCASE)"
                .to_string()
        }
        RuleField::Character => {
            params.push(Box::new(rule.value.clone()));
            "id IN (SELECT sf.photo_id FROM style_faces sf JOIN characters c ON c.id = sf.character_id \
             WHERE c.name = ? COLLATE NOCASE)"
                .to_string()
        }
        RuleField::StashLookup | RuleField::FansLookup => {
            params.push(Box::new(i64::from(rule.field == RuleField::FansLookup)));
            if rule.value == "No lookup recorded" {
                "(media_type = 1 AND id NOT IN (SELECT photo_id FROM stash_lookups WHERE provider = ?))".into()
            } else {
                params.push(Box::new(rule.value.clone()));
                "(media_type = 1 AND id IN (SELECT photo_id FROM stash_lookups WHERE provider = ? AND result = ?))".into()
            }
        }
        RuleField::StashFingerprint => {
            let has = "id IN (SELECT photo_id FROM video_metadata WHERE stash_phash <> 0)";
            match rule.value.as_str() {
                "Yes" => format!("(media_type = 1 AND {has})"),
                "No" => format!("(media_type = 1 AND NOT ({has}))"),
                _ => "0".into(),
            }
        }
        RuleField::StashMatched | RuleField::FansMatched => {
            let provider = i64::from(rule.field == RuleField::FansMatched);
            let exists = format!("id IN (SELECT photo_id FROM stash_matches WHERE provider = {provider})");
            match rule.value.as_str() {
                "Yes" => exists.to_string(),
                "No" => format!("NOT ({exists})"),
                _ => "0".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Folder, Photo, RuleField, RuleGroup, RuleMatch, RuleOp, TagSource, VirtualRule,
    };

    fn temp_lib() -> (Library, std::path::PathBuf) {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "pichouse-valbumtest-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&p);
        (Library::open_at(&p).unwrap(), p)
    }

    fn cleanup(p: std::path::PathBuf) {
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("db-wal"));
        let _ = std::fs::remove_file(p.with_extension("db-shm"));
    }

    #[test]
    fn migration_adds_group_id_to_pre_existing_db() {
        // Simulate a database created before rule groups existed: a
        // virtual_album_rules table with no group_id column and no
        // virtual_album_rule_groups table at all.
        let mut p = std::env::temp_dir();
        p.push(format!(
            "pichouse-migtest-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&p);
        {
            let conn = rusqlite::Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE virtual_albums (
                    id         INTEGER PRIMARY KEY AUTOINCREMENT,
                    name       TEXT NOT NULL,
                    parent_id  INTEGER,
                    position   INTEGER NOT NULL DEFAULT 0,
                    rule_match INTEGER NOT NULL DEFAULT 1
                 );
                 CREATE TABLE virtual_album_rules (
                    id       INTEGER PRIMARY KEY AUTOINCREMENT,
                    album_id INTEGER NOT NULL,
                    field    TEXT NOT NULL,
                    op       TEXT NOT NULL,
                    value    TEXT NOT NULL
                 );
                 INSERT INTO virtual_albums(name) VALUES('Old Album');
                 INSERT INTO virtual_album_rules(album_id, field, op, value)
                    VALUES(1, 'tag', 'has', 'vacation');",
            )
            .unwrap();
        }

        // Opening through the normal path runs the full schema (creating
        // virtual_album_rule_groups, since it's new) then migrate() (adding
        // group_id to the pre-existing virtual_album_rules table).
        let lib = Library::open_at(&p).unwrap();
        let rules = lib.virtual_album_rules(1).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].value, "vacation");
        assert!(lib.virtual_album_rule_groups(1).unwrap().is_empty());
        drop(lib);
        cleanup(p);
    }

    fn mk_photo(lib: &Library, fid: i64, name: &str, taken_at: i64) -> i64 {
        lib.upsert_photo(&Photo {
            folder_id: fid,
            path: format!("/tmp/vroot/{name}"),
            filename: name.into(),
            taken_at,
            ..Default::default()
        })
        .unwrap()
    }

    fn rule(field: RuleField, op: RuleOp, value: &str) -> VirtualRule {
        VirtualRule {
            id: 0,
            album_id: 0,
            field,
            op,
            value: value.into(),
        }
    }

    #[test]
    fn crud_nesting_and_cycle() {
        let (lib, p) = temp_lib();
        let a = lib.create_virtual_album("Trips", 0).unwrap();
        let sub = lib.create_virtual_album("2024", a).unwrap();
        let albums = lib.virtual_albums().unwrap();
        assert_eq!(albums.len(), 2);
        assert_eq!(albums.iter().find(|x| x.id == sub).unwrap().parent_id, a);

        // Cycle prevention: making the parent a child of its descendant is ignored.
        lib.set_virtual_album_parent(a, sub).unwrap();
        let parent_of_a = lib
            .virtual_albums()
            .unwrap()
            .iter()
            .find(|x| x.id == a)
            .unwrap()
            .parent_id;
        assert_eq!(parent_of_a, 0);

        lib.rename_virtual_album(a, "Journeys").unwrap();
        assert_eq!(
            lib.virtual_albums()
                .unwrap()
                .iter()
                .find(|x| x.id == a)
                .unwrap()
                .name,
            "Journeys"
        );

        // Deleting the parent cascades the sub-album.
        lib.delete_virtual_album(a).unwrap();
        assert!(lib.virtual_albums().unwrap().is_empty());
        cleanup(p);
    }

    #[test]
    fn mixed_library_operations() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                ..Default::default()
            })
            .unwrap();
        let insert = |name: &str, is_video, taken_at, mod_time| {
            lib.upsert_photo(&Photo {
                folder_id: fid,
                path: format!("/tmp/vroot/{name}"),
                filename: name.into(),
                is_video,
                taken_at,
                mod_time,
                scan_state: crate::model::PhotoScanState::Done,
                ..Default::default()
            })
            .unwrap()
        };
        let video = insert("Lake.MKV", true, 0, 200);
        let photo = insert("Lake.jpg", false, 100, 200);
        let both = [video, photo];
        let parent = lib.create_album("Trips", 0).unwrap();
        let child = lib.create_album("Lake", parent).unwrap();
        lib.add_folder_to_album(fid, child).unwrap();
        for items in [
            lib.photos_in_album(child).unwrap(),
            lib.photos_in_album_tree(parent).unwrap(),
        ] {
            assert_eq!(items.iter().map(|x| x.id).collect::<Vec<_>>(), both);
            assert!(items[0].is_video && !items[1].is_video);
        }
        assert_eq!(lib.photos_needing_tags(fid, false).unwrap(), [photo]);
        assert_eq!(lib.photos_needing_tags(0, true).unwrap(), [photo]);
        assert_eq!(lib.photos_needing_face_scan(10).unwrap(), [photo]);
        assert_eq!(lib.photos_needing_style_face_scan(10).unwrap(), [photo]);
        assert_eq!(
            lib.photos_needing_face_scan_in(&[fid], 10).unwrap(),
            [photo]
        );
        assert_eq!(
            lib.photos_needing_style_face_scan_in(&[fid], 10).unwrap(),
            [photo]
        );
        assert_eq!(
            lib.photos_in_folders(&[fid])
                .unwrap()
                .iter()
                .map(|x| x.id)
                .collect::<Vec<_>>(),
            [photo]
        );

        lib.add_tags_to_photos(&both, &["summer".into()]).unwrap();
        assert_eq!(lib.tags_for_photos(&both).unwrap()[0].count, 2);
        assert_eq!(lib.photo_ids_with_tag("SUMMER").unwrap(), both.into());
        assert_eq!(lib.search_photo_ids_by_tag("summ").unwrap(), both.into());
        let album = lib.create_virtual_album("Summer", 0).unwrap();
        let members = || {
            lib.photos_in_virtual_album(album)
                .unwrap()
                .into_iter()
                .map(|x| x.id)
                .collect::<Vec<_>>()
        };
        lib.add_photos_to_virtual_album(album, &both).unwrap();
        assert_eq!(members(), both);
        lib.remove_photos_from_virtual_album(album, &both).unwrap();
        assert!(members().is_empty());
        lib.set_virtual_album_rules(
            album,
            RuleMatch::And,
            &[
                rule(RuleField::Tag, RuleOp::Has, "summer"),
                rule(RuleField::Path, RuleOp::Contains, "vroot"),
                rule(RuleField::Filename, RuleOp::Contains, "lake"),
                rule(RuleField::Folder, RuleOp::Eq, &fid.to_string()),
            ],
        )
        .unwrap();
        assert_eq!(members(), both);
        lib.remove_photos_from_virtual_album(album, &[video])
            .unwrap();
        assert_eq!(members(), [photo]);
        lib.add_photos_to_virtual_album(album, &[video]).unwrap();
        lib.remove_tag_from_photos(&both, "summer").unwrap();
        assert_eq!(members(), [video]);
        assert!(lib.photo_ids_with_tag("summer").unwrap().is_empty());
        assert!(lib.search_photo_ids_by_tag("summ").unwrap().is_empty());
        drop(lib);
        cleanup(p);
    }

    #[test]
    fn video_rules_with_missing_metadata_rotation_and_tags() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                ..Default::default()
            })
            .unwrap();
        let photo = mk_photo(&lib, fid, "a.png", 0);
        let insert = |name: &str| {
            lib.upsert_photo(&Photo {
                folder_id: fid,
                path: format!("/tmp/vroot/{name}"),
                filename: name.into(),
                is_video: true,
                ..Default::default()
            })
            .unwrap()
        };
        let video = insert("b.mp4");
        let missing = insert("c.mkv");
        lib.lock().execute("INSERT INTO video_metadata(photo_id,width,height,rotation_cw,duration_ms,video_codec) VALUES(?1,1920,1080,90,90500,'hevc')", [video]).unwrap();
        lib.add_tags_to_photos(&[photo, video, missing], &["trip".into()])
            .unwrap();
        let album = lib.create_virtual_album("Clips", 0).unwrap();
        let matches = |rules: &[VirtualRule]| {
            lib.set_virtual_album_rules(album, RuleMatch::And, rules)
                .unwrap();
            let mut ids = lib
                .photos_in_virtual_album(album)
                .unwrap()
                .into_iter()
                .map(|p| p.id)
                .collect::<Vec<_>>();
            ids.sort_unstable();
            ids
        };
        assert_eq!(
            matches(&[rule(RuleField::MediaType, RuleOp::Eq, "Photo")]),
            [photo]
        );
        assert_eq!(
            matches(&[rule(RuleField::MediaType, RuleOp::Eq, "Video")]),
            [video, missing]
        );
        assert_eq!(matches(&[rule(RuleField::StashLookup, RuleOp::Eq, "No lookup recorded")]), [video, missing]);
        lib.lock().execute(
            "INSERT INTO stash_matches(photo_id,stash_scene_id,source,matched_at) \
             VALUES(?1,'s1','stashdb_api',0)",
            [video],
        ).unwrap();
        let unmatched = [
            rule(RuleField::MediaType, RuleOp::Eq, "Video"),
            rule(RuleField::StashMatched, RuleOp::Eq, "No"),
            rule(RuleField::FansMatched, RuleOp::Eq, "No"),
        ];
        assert_eq!(matches(&unmatched), [missing]);
        let sql = lib.virtual_album_member_sql(album).unwrap().0;
        assert_eq!(sql.matches("FROM stash_matches").count(), 1);
        assert_eq!(matches(&[rule(RuleField::StashLookup, RuleOp::Eq, "Matched")]), [video]);
        assert_eq!(matches(&[rule(RuleField::StashMatched, RuleOp::Eq, "Yes")]), [video]);
        assert_eq!(
            matches(&[rule(RuleField::StashMatched, RuleOp::Eq, "No")]),
            [photo, missing]
        );
        let ids = [photo, video, missing];
        assert_eq!(matches(&[rule(RuleField::StashFingerprint, RuleOp::Eq, "No")]), [video, missing]);
        lib.set_stash_phash(video, u64::MAX).unwrap();
        assert_eq!(matches(&[rule(RuleField::StashFingerprint, RuleOp::Eq, "Yes")]), [video]);
        assert_eq!(matches(&[rule(RuleField::StashFingerprint, RuleOp::Eq, "No")]), [missing]);
        let badges = lib.stash_badges(&ids).unwrap();
        assert_eq!(badges.matched, std::collections::HashSet::from([video]));
        assert_eq!(badges.fingerprinted, badges.matched);
        assert!(lib.review_stash_match(video, "s1", false).unwrap());
        assert_eq!(matches(&unmatched), [video, missing]);
        assert_eq!(matches(&[rule(RuleField::StashLookup, RuleOp::Eq, "Rejected")]), [video]);
        assert_eq!(matches(&[rule(RuleField::StashLookup, RuleOp::Eq, "No lookup recorded")]), [missing]);
        let badges = lib.stash_badges(&ids).unwrap();
        assert!(badges.matched.is_empty());
        assert!(badges.fingerprinted.contains(&video));
        assert!(matches(&[rule(RuleField::StashMatched, RuleOp::Eq, "Yes")]).is_empty());
        assert_eq!(matches(&[rule(RuleField::StashMatched, RuleOp::Eq, "No")]), ids);
        lib.lock().execute("INSERT INTO stash_matches(photo_id,provider,stash_scene_id,source,matched_at)
            VALUES(?1,1,'fans-1','fansdb_api',42)", [video]).unwrap();
        assert_eq!(matches(&unmatched), [missing]);
        lib.set_virtual_album_rules(album, RuleMatch::Or, &unmatched[1..]).unwrap();
        assert_eq!(lib.photos_in_virtual_album(album).unwrap().len(), 3);
        assert_eq!(matches(&[rule(RuleField::FansMatched, RuleOp::Eq, "Yes")]), [video]);
        assert!(matches(&[rule(RuleField::StashMatched, RuleOp::Eq, "Yes")]).is_empty());
        assert_eq!(matches(&[rule(RuleField::FansLookup, RuleOp::Eq, "Matched")]), [video]);
        assert_eq!(matches(&[rule(RuleField::StashLookup, RuleOp::Eq, "Rejected")]), [video]);
        let rules = [
            rule(RuleField::DurationMin, RuleOp::Gte, "90500"),
            rule(RuleField::DurationMax, RuleOp::Lte, "90500"),
            rule(RuleField::Resolution, RuleOp::Eq, "1080x1920"),
            rule(RuleField::VideoCodec, RuleOp::Eq, "HEVC"),
            rule(RuleField::Tag, RuleOp::Has, "trip"),
        ];
        for r in &rules[..4] {
            assert_eq!(matches(std::slice::from_ref(r)), [video]);
        }
        assert_eq!(matches(&rules), [video]);
        lib.remove_tag_from_photos(&[video], "trip").unwrap();
        assert!(matches(&rules).is_empty());
        assert!(matches(&[rule(RuleField::DurationMin, RuleOp::Gte, "90501")]).is_empty());
        assert!(matches(&[rule(RuleField::DurationMax, RuleOp::Lte, "90499")]).is_empty());
        drop(lib);
        cleanup(p);
    }

    #[test]
    fn video_date_rules_use_file_date_only_without_capture_date() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                ..Default::default()
            })
            .unwrap();
        let insert = |name: &str, taken_at, mod_time| {
            lib.upsert_photo(&Photo {
                folder_id: fid,
                path: format!("/tmp/vroot/{name}"),
                filename: name.into(),
                is_video: true,
                taken_at,
                mod_time,
                ..Default::default()
            })
            .unwrap()
        };
        let file = insert("a.mp4", 0, 200);
        let capture = insert("b.mkv", 100, 300);
        insert("unknown.mp4", 0, 0);
        let photo = mk_photo(&lib, fid, "photo.jpg", 0);
        let album = lib.create_virtual_album("Date", 0).unwrap();
        let matches = |r| {
            lib.set_virtual_album_rules(album, RuleMatch::And, &[r])
                .unwrap();
            lib.photos_in_virtual_album(album)
                .unwrap()
                .into_iter()
                .map(|x| x.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            matches(rule(RuleField::DateFrom, RuleOp::Gte, "200")),
            [file]
        );
        assert_eq!(
            matches(rule(RuleField::DateTo, RuleOp::Lte, "100")),
            [photo, capture]
        );
        drop(lib);
        cleanup(p);
    }

    #[test]
    fn manual_membership_roundtrip() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 1,
                year: 2024,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 100);
        let p2 = mk_photo(&lib, fid, "b.jpg", 200);
        let al = lib.create_virtual_album("Manual", 0).unwrap();

        lib.add_photos_to_virtual_album(al, &[p1, p2]).unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p1, p2]); // ordered by taken_at

        // Removing a pin (no rules) drops it outright.
        lib.remove_photos_from_virtual_album(al, &[p1]).unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p2]);
        cleanup(p);
    }

    #[test]
    fn rule_tag_and_date_with_and_or() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 1,
                year: 2024,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 1_000);
        let p2 = mk_photo(&lib, fid, "b.jpg", 5_000);
        let p3 = mk_photo(&lib, fid, "c.jpg", 9_000);
        lib.add_photo_tags(p1, &["vacation".into()], TagSource::User)
            .unwrap();
        lib.add_photo_tags(p2, &["vacation".into()], TagSource::User)
            .unwrap();

        let al = lib.create_virtual_album("Smart", 0).unwrap();

        // OR: tag=vacation OR date in [8000, ..] => p1, p2 (tag) + p3 (date).
        lib.set_virtual_album_rules(
            al,
            RuleMatch::Or,
            &[
                rule(RuleField::Tag, RuleOp::Has, "vacation"),
                rule(RuleField::DateFrom, RuleOp::Gte, "8000"),
            ],
        )
        .unwrap();
        let mut ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec![p1, p2, p3]);

        // AND: tag=vacation AND date >= 3000 => only p2.
        lib.set_virtual_album_rules(
            al,
            RuleMatch::And,
            &[
                rule(RuleField::Tag, RuleOp::Has, "vacation"),
                rule(RuleField::DateFrom, RuleOp::Gte, "3000"),
            ],
        )
        .unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p2]);
        cleanup(p);
    }

    #[test]
    fn pin_and_exclusion_over_rules() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 1,
                year: 2024,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 1_000);
        let p2 = mk_photo(&lib, fid, "b.jpg", 2_000);
        let p3 = mk_photo(&lib, fid, "c.jpg", 3_000);
        lib.add_photo_tags(p1, &["dog".into()], TagSource::User)
            .unwrap();
        lib.add_photo_tags(p2, &["dog".into()], TagSource::User)
            .unwrap();

        let al = lib.create_virtual_album("Mixed", 0).unwrap();
        lib.set_virtual_album_rules(
            al,
            RuleMatch::Or,
            &[rule(RuleField::Tag, RuleOp::Has, "dog")],
        )
        .unwrap();

        // Rules match p1, p2. Pin p3 in, exclude p1.
        lib.add_photos_to_virtual_album(al, &[p3]).unwrap();
        lib.remove_photos_from_virtual_album(al, &[p1]).unwrap();

        let mut ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec![p2, p3]);
        assert_eq!(lib.virtual_album_photo_count(al).unwrap(), 2);
        cleanup(p);
    }

    #[test]
    fn person_rule_matches_photos_of_that_person() {
        use crate::model::Face;
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 100);
        let p2 = mk_photo(&lib, fid, "b.jpg", 200);
        // p1 has a face of Alice, p2 does not.
        let f = lib
            .insert_face(&Face {
                photo_id: p1,
                embedding: vec![1.0, 0.0],
                ..Default::default()
            })
            .unwrap();
        let alice = lib.create_person("Alice").unwrap();
        lib.set_face_person(f, alice).unwrap();

        let al = lib.create_virtual_album("Alice photos", 0).unwrap();
        lib.set_virtual_album_rules(
            al,
            RuleMatch::Or,
            &[rule(RuleField::Person, RuleOp::Has, "Alice")],
        )
        .unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p1]);
        assert!(!ids.contains(&p2));
        cleanup(p);
    }

    #[test]
    fn path_rule_matches_full_path_not_just_filename() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        // p1 lives under a "Xennos" subdirectory that isn't part of its filename.
        let p1 = lib
            .upsert_photo(&Photo {
                folder_id: fid,
                path: "/tmp/vroot/Xennos/1001530 Extra Funding 3/test.png".into(),
                filename: "test.png".into(),
                taken_at: 100,
                ..Default::default()
            })
            .unwrap();
        let p2 = mk_photo(&lib, fid, "other.png", 200);

        let al = lib.create_virtual_album("Xennos", 0).unwrap();

        // "Filename contains" cannot see the directory component.
        lib.set_virtual_album_rules(
            al,
            RuleMatch::Or,
            &[rule(RuleField::Filename, RuleOp::Contains, "Xennos")],
        )
        .unwrap();
        assert!(lib.photos_in_virtual_album(al).unwrap().is_empty());

        // "Path contains" matches on the full path.
        lib.set_virtual_album_rules(
            al,
            RuleMatch::Or,
            &[rule(RuleField::Path, RuleOp::Contains, "Xennos")],
        )
        .unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p1]);
        assert!(!ids.contains(&p2));
        cleanup(p);
    }

    #[test]
    fn character_rule_matches_photos_of_that_character() {
        use crate::model::StyleFace;
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 100);
        let p2 = mk_photo(&lib, fid, "b.jpg", 200);
        // p1 has a style face of Kyubey, p2 does not.
        let sf = lib
            .insert_style_face(&StyleFace {
                photo_id: p1,
                embedding: vec![1.0, 0.0],
                ..Default::default()
            })
            .unwrap();
        let kyubey = lib.create_character("Kyubey").unwrap();
        lib.set_style_face_character(sf, kyubey).unwrap();

        let al = lib.create_virtual_album("Kyubey photos", 0).unwrap();
        lib.set_virtual_album_rules(
            al,
            RuleMatch::Or,
            &[rule(RuleField::Character, RuleOp::Has, "Kyubey")],
        )
        .unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p1]);
        assert!(!ids.contains(&p2));
        cleanup(p);
    }

    #[test]
    fn rule_group_ors_within_a_top_level_and() {
        // Tag = vacation AND (Person = Alice OR Person = Bob).
        use crate::model::Face;
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 100); // vacation + Alice: matches
        let p2 = mk_photo(&lib, fid, "b.jpg", 200); // vacation + Bob: matches
        let p3 = mk_photo(&lib, fid, "c.jpg", 300); // vacation only, no person: excluded
        let p4 = mk_photo(&lib, fid, "d.jpg", 400); // Alice only, no tag: excluded
        for pid in [p1, p2, p3] {
            lib.add_photo_tags(pid, &["vacation".into()], TagSource::User)
                .unwrap();
        }
        let alice = lib.create_person("Alice").unwrap();
        let bob = lib.create_person("Bob").unwrap();
        for (pid, person) in [(p1, alice), (p4, alice), (p2, bob)] {
            let f = lib
                .insert_face(&Face {
                    photo_id: pid,
                    embedding: vec![1.0, 0.0],
                    ..Default::default()
                })
                .unwrap();
            lib.set_face_person(f, person).unwrap();
        }

        let al = lib.create_virtual_album("Vacation people", 0).unwrap();
        lib.set_virtual_album_rules_grouped(
            al,
            RuleMatch::And,
            &[rule(RuleField::Tag, RuleOp::Has, "vacation")],
            &[RuleGroup {
                id: 0,
                rule_match: RuleMatch::Or,
                rules: vec![
                    rule(RuleField::Person, RuleOp::Has, "Alice"),
                    rule(RuleField::Person, RuleOp::Has, "Bob"),
                ],
            }],
        )
        .unwrap();
        let mut ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec![p1, p2]);
        cleanup(p);
    }

    #[test]
    fn empty_rule_group_contributes_no_clause() {
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 100);
        lib.add_photo_tags(p1, &["vacation".into()], TagSource::User)
            .unwrap();

        let al = lib.create_virtual_album("Solo", 0).unwrap();
        lib.set_virtual_album_rules_grouped(
            al,
            RuleMatch::And,
            &[rule(RuleField::Tag, RuleOp::Has, "vacation")],
            &[RuleGroup {
                id: 0,
                rule_match: RuleMatch::Or,
                rules: vec![],
            }],
        )
        .unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p1]);
        cleanup(p);
    }

    #[test]
    fn rules_entirely_in_groups_still_match() {
        // No top-level rules at all: two OR-groups combined by the album's AND.
        let (lib, p) = temp_lib();
        let fid = lib
            .upsert_folder(&Folder {
                path: "/tmp/vroot".into(),
                name: "vroot".into(),
                mtime: 0,
                year: 2020,
                ..Default::default()
            })
            .unwrap();
        let p1 = mk_photo(&lib, fid, "a.jpg", 100);
        lib.add_photo_tags(p1, &["vacation".into()], TagSource::User)
            .unwrap();
        lib.add_photo_tags(p1, &["sunny".into()], TagSource::User)
            .unwrap();
        let p2 = mk_photo(&lib, fid, "b.jpg", 200);
        lib.add_photo_tags(p2, &["vacation".into()], TagSource::User)
            .unwrap();

        let al = lib.create_virtual_album("Grouped only", 0).unwrap();
        lib.set_virtual_album_rules_grouped(
            al,
            RuleMatch::And,
            &[],
            &[
                RuleGroup {
                    id: 0,
                    rule_match: RuleMatch::Or,
                    rules: vec![rule(RuleField::Tag, RuleOp::Has, "vacation")],
                },
                RuleGroup {
                    id: 0,
                    rule_match: RuleMatch::Or,
                    rules: vec![rule(RuleField::Tag, RuleOp::Has, "sunny")],
                },
            ],
        )
        .unwrap();
        let ids: Vec<i64> = lib
            .photos_in_virtual_album(al)
            .unwrap()
            .iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, vec![p1]);
        cleanup(p);
    }
}
