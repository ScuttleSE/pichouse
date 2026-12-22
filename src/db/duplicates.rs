//! Database access for the duplicate image finder.
//!
//! The finder works over a scope of folders (derived from albums by the UI). It
//! reads the in-scope photos, backfills any missing perceptual hash, and hard
//! deletes a chosen "worse" copy. Deletion removes the file from disk and the
//! row from `photos`. The schema's `ON DELETE CASCADE` foreign keys clean up
//! tags, edits, faces, and album membership.

use rusqlite::{params, OptionalExtension};

use super::library::map_photo;
use super::Result;
use crate::db::Library;
use crate::model::Photo;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const PHOTO_COLS: &str = "id, folder_id, path, filename, size, mod_time, taken_at, \
     width, height, hash, thumb_ready, orientation, ai_status, scan_state, missing, added_at, phash, skip_face_scan, media_type";

impl Library {
    /// Load the non-missing photos in a set of folders, ready for the duplicate
    /// scan. An empty `folder_ids` returns an empty list.
    pub fn photos_in_folders(&self, folder_ids: &[i64]) -> Result<Vec<Photo>> {
        if folder_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = folder_ids
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT {PHOTO_COLS} FROM photos \
             WHERE media_type = 0 AND missing = 0 AND folder_id IN ({placeholders}) \
             ORDER BY id ASC"
        );
        let conn = self.lock();
        let mut stmt = conn.prepare(&sql)?;
        let ids: Vec<&dyn rusqlite::ToSql> =
            folder_ids.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(ids.as_slice(), map_photo)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Ban a pair of photos from ever grouping as duplicates again. Stores the
    /// pair normalised (low id first) so the ban is order independent. Idempotent.
    pub fn ban_dup_pair(&self, a: i64, b: i64) -> Result<()> {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let conn = self.lock();
        conn.execute(
            "INSERT INTO dup_bans(photo_a, photo_b, banned_at) VALUES(?1, ?2, ?3)
             ON CONFLICT(photo_a, photo_b) DO NOTHING",
            params![lo, hi, super::library::now()],
        )?;
        Ok(())
    }

    /// Remove a duplicate-pair ban, so the pair can match again.
    pub fn unban_dup_pair(&self, a: i64, b: i64) -> Result<()> {
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let conn = self.lock();
        conn.execute(
            "DELETE FROM dup_bans WHERE photo_a = ?1 AND photo_b = ?2",
            params![lo, hi],
        )?;
        Ok(())
    }

    /// All banned duplicate pairs as a set of normalised `(low, high)` ids, for
    /// the duplicate engine to skip.
    pub fn banned_dup_pairs(&self) -> Result<std::collections::HashSet<(i64, i64)>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare("SELECT photo_a, photo_b FROM dup_bans")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = std::collections::HashSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out)
    }

    /// Every banned pair with both photos, newest ban first, for the "Banned
    /// Matches" review view. Skips a ban whose photos are gone.
    pub fn banned_dup_photo_pairs(&self) -> Result<Vec<(Photo, Photo)>> {
        let conn = self.read_lock();
        let sql = format!(
            "SELECT {} FROM photos WHERE id IN (SELECT photo_a FROM dup_bans UNION SELECT photo_b FROM dup_bans)",
            PHOTO_COLS
        );
        let mut by_id: std::collections::HashMap<i64, Photo> = std::collections::HashMap::new();
        {
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_photo)?;
            for p in rows {
                let p = p?;
                by_id.insert(p.id, p);
            }
        }
        let mut pairs = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT photo_a, photo_b FROM dup_bans ORDER BY banned_at DESC, photo_a ASC",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (a, b) = row?;
                if let (Some(pa), Some(pb)) = (by_id.get(&a), by_id.get(&b)) {
                    pairs.push((pa.clone(), pb.clone()));
                }
            }
        }
        Ok(pairs)
    }

    /// The number of banned duplicate pairs (for the sidebar count).
    pub fn banned_dup_count(&self) -> Result<i64> {
        let conn = self.read_lock();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM dup_bans", [], |r| r.get(0))?;
        Ok(n)
    }

    /// Remove every duplicate-pair ban.
    pub fn clear_all_dup_bans(&self) -> Result<usize> {
        let conn = self.lock();
        Ok(conn.execute("DELETE FROM dup_bans", [])?)
    }

    /// Store the perceptual hash of each photo, in one transaction (backfill
    /// path). See `backfill` for the conditions and the result.
    pub fn set_photo_phashes(&self, photos: &[&Photo]) -> Result<Vec<(i64, Option<Photo>)>> {
        self.backfill(photos, "phash", "0", |p| Box::new(p.phash as i64))
    }

    /// Store the content hash of each photo, in one transaction (backfill
    /// path). See `backfill` for the conditions and the result.
    pub fn set_photo_hashes(&self, photos: &[&Photo]) -> Result<Vec<(i64, Option<Photo>)>> {
        self.backfill(photos, "hash", "''", |p| Box::new(p.hash.clone()))
    }

    /// Fill `column` only if it is still empty and the row still describes the
    /// same file version (path, size, modification time). Indexing can change
    /// the row while the caller computes the hash. Returns, for each row that
    /// was not written, its id and its current record.
    fn backfill(
        &self,
        photos: &[&Photo],
        column: &str,
        empty: &str,
        value: impl Fn(&Photo) -> Box<dyn rusqlite::ToSql>,
    ) -> Result<Vec<(i64, Option<Photo>)>> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let mut skipped = Vec::new();
        {
            let mut update = tx.prepare(&format!(
                "UPDATE photos SET {column} = ?1 \
                 WHERE id = ?2 AND path = ?3 AND size = ?4 AND mod_time = ?5 AND {column} = {empty}"
            ))?;
            let mut current = tx.prepare(&format!("SELECT {PHOTO_COLS} FROM photos WHERE id = ?1"))?;
            for p in photos {
                if update.execute(params![value(p), p.id, p.path, p.size, p.mod_time])? == 0 {
                    let now = current.query_row(params![p.id], map_photo).optional()?;
                    skipped.push((p.id, now));
                }
            }
        }
        tx.commit()?;
        Ok(skipped)
    }

    /// Delete the `marked` photos of one duplicate group. Deletes nothing
    /// unless an unmarked photo of the group still has its content on disk.
    /// Returns the result for each marked photo.
    pub fn delete_duplicate_group<'a>(
        &self,
        group: &'a [Photo],
        marked: &HashSet<i64>,
    ) -> Vec<(&'a Photo, Result<()>)> {
        let (victims, others): (Vec<&Photo>, Vec<&Photo>) =
            group.iter().partition(|p| marked.contains(&p.id));
        if victims.is_empty() {
            return Vec::new();
        }
        let copies: Vec<PathBuf> = others
            .iter()
            .filter(|p| {
                !p.hash.is_empty()
                    && crate::scan::hash_file(Path::new(&p.path)).is_ok_and(|h| h == p.hash)
            })
            .filter_map(|p| std::fs::canonicalize(&p.path).ok())
            .collect();
        victims
            .into_iter()
            .map(|v| {
                // A copy that is a symlink to the victim is lost with it.
                let is_link = std::fs::symlink_metadata(&v.path).is_ok_and(|m| m.is_symlink());
                let real = std::fs::canonicalize(&v.path).ok();
                let remains = copies.iter().any(|c| is_link || Some(c) != real.as_ref());
                let result = if remains {
                    self.delete_photo_hard(v.id, &v.path, &v.hash)
                } else {
                    Err(std::io::Error::other("no unmarked copy passed the check").into())
                };
                (v, result)
            })
            .collect()
    }

    /// Hard delete a photo: remove the file from disk and the row (cascading
    /// to tags/edits/faces/album membership). The file must still have the
    /// content hash `hash` from the duplicate results. The row delete commits
    /// only when the file is gone. An absent file counts as success.
    pub(crate) fn delete_photo_hard(&self, id: i64, path: &str, hash: &str) -> Result<()> {
        self.delete_photo_with(id, path, hash, |p| std::fs::remove_file(p))
    }

    fn delete_photo_with(
        &self,
        id: i64,
        path: &str,
        hash: &str,
        remove: impl FnOnce(&str) -> std::io::Result<()>,
    ) -> Result<()> {
        if hash.is_empty() {
            return Err(std::io::Error::other("the photo has no content hash").into());
        }
        // Read the file before the write lock. A large file takes a long time.
        let present = match crate::scan::hash_file(std::path::Path::new(path)) {
            Ok(h) if h == hash => true,
            Ok(_) => return Err(std::io::Error::other("the file content changed").into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        {
            let mut conn = self.lock();
            let tx = conn.transaction()?;
            // Fails when the id is gone or the row now has a different path.
            tx.query_row(
                "SELECT 1 FROM photos WHERE id = ?1 AND path = ?2",
                params![id, path],
                |_| Ok(()),
            )?;
            tx.execute("DELETE FROM photos WHERE id = ?1", params![id])?;
            // An absent file was not verified, so do not remove it.
            if present {
                match remove(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()), // the drop rolls back
                }
            }
            tx.commit()?;
        }
        self.invalidate_count_cache();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Folder, PhotoEdit, TagSource};
    use std::io::ErrorKind;

    #[test]
    fn failed_file_delete_keeps_the_record() {
        let dir = std::env::temp_dir().join(format!("pichouse-harddel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.jpg");
        std::fs::write(&file, b"x").unwrap();
        let path = file.to_string_lossy().into_owned();
        let hash = crate::scan::hash_file(&file).unwrap();

        let lib = Library::open_at(dir.join("library.db")).unwrap();
        let folder_id = lib
            .upsert_folder(&Folder {
                path: dir.to_string_lossy().into_owned(),
                name: "d".into(),
                ..Default::default()
            })
            .unwrap();
        let add = || {
            let id = lib
                .upsert_photo_structure(&Photo {
                    folder_id,
                    path: path.clone(),
                    filename: "a.jpg".into(),
                    ..Default::default()
                })
                .unwrap();
            lib.add_photo_tags(id, &["keep".to_string()], TagSource::User).unwrap();
            lib.set_photo_edit(&PhotoEdit { photo_id: id, brightness: 7, ..Default::default() })
                .unwrap();
            id
        };

        let id = add();
        let denied = lib.delete_photo_with(id, &path, &hash, |_| {
            Err(ErrorKind::PermissionDenied.into())
        });
        assert!(denied.is_err());
        assert!(file.exists());
        assert!(lib.photo_by_id(id).unwrap().is_some());
        assert_eq!(lib.photo_tags(id).unwrap().len(), 1);
        assert_eq!(lib.photo_edit(id).unwrap().brightness, 7);

        assert!(lib.delete_photo_hard(id, "/not/this/path", &hash).is_err());
        assert!(lib.delete_photo_hard(id, &path, "").is_err());
        assert!(file.exists());

        lib.delete_photo_hard(id, &path, &hash).unwrap();
        assert!(!file.exists());
        assert!(lib.photo_by_id(id).unwrap().is_none());

        let id = add();
        lib.delete_photo_hard(id, &path, &hash).unwrap();
        assert!(lib.photo_by_id(id).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder with one row and one identical file for each name.
    fn copies(tag: &str, names: &[&str]) -> (Library, PathBuf, Vec<Photo>) {
        let dir = std::env::temp_dir().join(format!("pichouse-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lib = Library::open_at(dir.join("library.db")).unwrap();
        let folder_id = lib
            .upsert_folder(&Folder {
                path: dir.to_string_lossy().into_owned(),
                name: "d".into(),
                ..Default::default()
            })
            .unwrap();
        for name in names {
            let file = dir.join(name);
            std::fs::write(&file, b"same").unwrap();
            let id = lib
                .upsert_photo_structure(&Photo {
                    folder_id,
                    path: file.to_string_lossy().into_owned(),
                    filename: name.to_string(),
                    ..Default::default()
                })
                .unwrap();
            let hash = crate::scan::hash_file(&file).unwrap();
            lib.enrich_photo(id, 0, 1, 1, &hash, 0).unwrap();
            lib.add_photo_tags(id, &["keep".to_string()], TagSource::User).unwrap();
            lib.set_photo_edit(&PhotoEdit { photo_id: id, brightness: 7, ..Default::default() })
                .unwrap();
        }
        let mut photos = lib.photos_in_folders(&[folder_id]).unwrap();
        photos.sort_by(|a, b| a.filename.cmp(&b.filename));
        (lib, dir, photos)
    }

    fn assert_intact(lib: &Library, p: &Photo) {
        assert!(Path::new(&p.path).exists());
        assert_eq!(lib.photo_tags(p.id).unwrap().len(), 1);
        assert_eq!(lib.photo_edit(p.id).unwrap().brightness, 7);
    }

    #[test]
    fn group_delete_needs_a_remaining_copy() {
        for replace in [false, true] {
            let (lib, dir, photos) = copies(&format!("nocopy{replace}"), &["a.jpg", "b.jpg"]);
            if replace {
                std::fs::write(&photos[0].path, b"other").unwrap();
            } else {
                std::fs::remove_file(&photos[0].path).unwrap();
            }
            let marked = HashSet::from([photos[1].id]);
            let results = lib.delete_duplicate_group(&photos, &marked);
            assert_eq!(results.len(), 1);
            assert!(results[0].1.is_err());
            assert_intact(&lib, &photos[1]);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn group_delete_accepts_a_third_copy() {
        let (lib, dir, photos) = copies("third", &["a.jpg", "b.jpg", "c.jpg"]);
        std::fs::remove_file(&photos[0].path).unwrap();
        let results = lib.delete_duplicate_group(&photos, &HashSet::from([photos[1].id]));
        assert!(results[0].1.is_ok());
        assert!(!Path::new(&photos[1].path).exists());
        assert!(lib.photo_by_id(photos[1].id).unwrap().is_none());
        assert_intact(&lib, &photos[2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn group_delete_keeps_the_last_real_file() {
        let (lib, dir, photos) = copies("lastfile", &["a.jpg", "b.jpg"]);
        let all = photos.iter().map(|p| p.id).collect();
        assert!(lib.delete_duplicate_group(&photos, &all).iter().all(|r| r.1.is_err()));

        std::fs::remove_file(&photos[0].path).unwrap();
        std::os::unix::fs::symlink(&photos[1].path, &photos[0].path).unwrap();
        let results = lib.delete_duplicate_group(&photos, &HashSet::from([photos[1].id]));
        assert!(results[0].1.is_err());
        assert_intact(&lib, &photos[1]);
        assert_intact(&lib, &photos[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
