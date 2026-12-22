//! The profile owns one automatic poster per video. The grid size does not affect the key.
use super::{Library, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Key {
    pub id: i64,
    pub size: i64,
    pub mtime: i64,
}

impl Library {
    /// Read the path and display rotation only while this version is current.
    pub fn poster_source(&self, key: Key) -> Result<Option<(String, i32)>> {
        Ok(self
            .read_lock()
            .query_row(
                "SELECT p.path, COALESCE(v.rotation_cw,0) FROM photos p
             LEFT JOIN video_metadata v ON v.photo_id=p.id
             WHERE p.id=?1 AND p.size=?2 AND p.mod_time=?3 AND p.media_type=1 AND p.missing=0",
                params![key.id, key.size, key.mtime],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
}

pub struct VideoThumbs(Connection);

impl VideoThumbs {
    pub fn open_at(dir: &Path) -> Result<Self> {
        let db = Connection::open(dir.join("video-thumbs.db"))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS posters(
                photo_id INTEGER PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL,
                rotation_cw INTEGER NOT NULL, pts_ms INTEGER NOT NULL, jpeg BLOB NOT NULL
            );",
        )?;
        Ok(Self(db))
    }

    pub fn get(&self, key: Key, rotation: i32) -> Result<Option<Vec<u8>>> {
        Ok(self.0.query_row("SELECT jpeg FROM posters WHERE photo_id=?1 AND size=?2 AND mtime=?3 AND rotation_cw=?4",
            params![key.id,key.size,key.mtime,rotation], |row| row.get(0)).optional()?)
    }

    pub fn put(&self, key: Key, rotation: i32, pts_ms: i64, jpeg: &[u8]) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO posters(photo_id,size,mtime,rotation_cw,pts_ms,jpeg)
            VALUES(?1,?2,?3,?4,?5,?6)",
            params![key.id, key.size, key.mtime, rotation, pts_ms, jpeg],
        )?;
        Ok(())
    }

    pub fn stats(&self) -> Result<(u64, u64)> {
        Ok(self.0.query_row(
            "SELECT COUNT(*), COALESCE(SUM(length(jpeg)),0) FROM posters",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    pub fn clear(&self) -> Result<()> {
        self.0
            .execute_batch("DELETE FROM posters; VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_rotation_profiles_and_cleanup() {
        let root = std::env::temp_dir().join(format!("pichouse-posters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let a = VideoThumbs::open_at(&root).unwrap();
        let b = VideoThumbs::open_at(&other).unwrap();
        let key = Key {
            id: 7,
            size: 20,
            mtime: 3,
        };
        a.put(key, 90, 200, b"jpeg").unwrap();
        assert_eq!(a.get(key, 90).unwrap().unwrap(), b"jpeg");
        assert!(b.get(key, 90).unwrap().is_none());
        assert!(a.get(key, 0).unwrap().is_none());
        assert!(a.get(Key { size: 21, ..key }, 90).unwrap().is_none());
        let updated = Key { mtime: 4, ..key };
        assert!(a.get(updated, 90).unwrap().is_none());
        a.put(updated, 90, 210, b"new").unwrap();
        assert_eq!(a.stats().unwrap(), (1, 3));
        b.put(key, 90, 210, b"other").unwrap();
        a.clear().unwrap();
        assert_eq!(a.stats().unwrap(), (0, 0));
        assert_eq!(b.stats().unwrap(), (1, 5));
        drop((a, b));
        std::fs::remove_dir_all(root).unwrap();
    }
}
