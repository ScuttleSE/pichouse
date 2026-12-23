//! Keep each error until the same operation succeeds or the file changes.
pub use super::video_thumbs::Key;
use super::{library::map_photo, Library, Result};
use crate::model::Photo;
use rusqlite::params;

impl From<&Photo> for Key {
    fn from(p: &Photo) -> Self {
        Self {
            id: p.id,
            size: p.size,
            mtime: p.mod_time,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum Problem {
    Video = 1,
    Image = 2,
    Metadata = 3,
    Thumbnail = 4,
    Read = 5,
}

impl Problem {
    pub const ALL: [Self; 5] = [
        Self::Video,
        Self::Image,
        Self::Metadata,
        Self::Thumbnail,
        Self::Read,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Unplayable videos",
            Self::Image => "Image decoding errors",
            Self::Metadata => "Metadata errors",
            Self::Thumbnail => "Thumbnail errors",
            Self::Read => "Read errors",
        }
    }
}

pub type Counts = [i64; 6];

impl Library {
    pub fn watch_problems(&self) -> async_channel::Receiver<()> {
        let (tx, rx) = async_channel::bounded(1);
        *self.problem_changes.lock().unwrap() = Some(tx);
        rx
    }

    pub fn problem_counts(&self) -> Result<Counts> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare("SELECT m.photo_id,m.kind FROM media_problems m CROSS JOIN photos p
            ON p.id=m.photo_id WHERE p.missing=0 GROUP BY m.photo_id,m.kind ORDER BY m.photo_id,m.kind")?;
        let mut rows = stmt.query([])?;
        let mut counts = [0; 6];
        let mut last = None;
        while let Some(row) = rows.next()? {
            let id = row.get::<_, i64>(0)?;
            if last != Some(id) {
                counts[0] += 1;
                last = Some(id);
            }
            if let Some(count) = counts.get_mut(row.get::<_, usize>(1)?) {
                *count += 1;
            }
        }
        Ok(counts)
    }

    pub fn problem_files(&self, kind: Option<Problem>) -> Result<Vec<Photo>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare("SELECT id,folder_id,path,filename,size,mod_time,taken_at,width,height,hash,
            thumb_ready,orientation,ai_status,scan_state,missing,added_at,phash,skip_face_scan,media_type
            FROM photos WHERE missing=0 AND id IN (SELECT photo_id FROM media_problems WHERE ?1 IS NULL OR kind=?1)
            ORDER BY folder_id,filename")?;
        let rows = stmt.query_map([kind.map(|p| p as i64)], map_photo)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn problem_details(&self, id: i64) -> Result<Vec<String>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT kind,level,detail FROM media_problems WHERE photo_id=?1 ORDER BY kind,level",
        )?;
        let rows = stmt.query_map([id], |r| {
            let kind = r.get::<_, i64>(0)?;
            let name = Problem::ALL
                .into_iter()
                .find(|p| *p as i64 == kind)
                .map_or("Error", Problem::label);
            let scope = if r.get::<_, i64>(1)? == 2 {
                " (full check)"
            } else {
                ""
            };
            Ok(format!("{name}{scope}: {}", r.get::<_, String>(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn record_problem(&self, key: Key, kind: Problem, error: Option<&str>) {
        if let Err(e) = self.save_problem(key, kind, 1, error) {
            log::warn!("Cannot save the media result for {}: {e}", key.id);
        }
    }

    pub(crate) fn save_problem(
        &self,
        key: Key,
        kind: Problem,
        level: i64,
        error: Option<&str>,
    ) -> Result<()> {
        if error.is_none() && !self.read_lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM media_problems WHERE photo_id=?1 AND kind=?2 AND level=?3)",
            params![key.id,kind as i64,level], |r| r.get::<_, bool>(0))? { return Ok(()) }
        let changed = if let Some(error) = error {
            let detail: String = error.chars().take(512).collect();
            self.lock().execute("INSERT INTO media_problems(photo_id,kind,level,detail)
                SELECT id,?4,?5,?6 FROM photos WHERE id=?1 AND size=?2 AND mod_time=?3 AND missing=0
                ON CONFLICT(photo_id,kind,level) DO UPDATE SET detail=excluded.detail WHERE detail<>excluded.detail",
                params![key.id,key.size,key.mtime,kind as i64,level,detail])?
        } else {
            self.lock().execute("DELETE FROM media_problems WHERE photo_id=?1 AND kind=?4 AND level=?5
                AND EXISTS(SELECT 1 FROM photos WHERE id=?1 AND size=?2 AND mod_time=?3 AND missing=0)",
                params![key.id,key.size,key.mtime,kind as i64,level])?
        };
        if changed > 0 {
            if let Some(tx) = self.problem_changes.lock().unwrap().as_ref() {
                let _ = tx.try_send(());
            }
        }
        Ok(())
    }

    pub(crate) fn media_batch(
        &self,
        after: i64,
        end: i64,
        level: i64,
    ) -> Result<Vec<(Key, String, bool)>> {
        let conn = self.read_lock();
        let mut stmt = conn.prepare(
            "SELECT id,path,size,mod_time,media_type FROM photos p
            WHERE id>?1 AND id<=?2 AND missing=0 AND (
                NOT EXISTS(SELECT 1 FROM media_checks WHERE photo_id=p.id AND level>=?3)
                OR EXISTS(SELECT 1 FROM media_problems WHERE photo_id=p.id AND level<=?3))
            ORDER BY id LIMIT 128",
        )?;
        let rows = stmt.query_map(params![after, end, level], |r| {
            Ok((
                Key {
                    id: r.get(0)?,
                    size: r.get(2)?,
                    mtime: r.get(3)?,
                },
                r.get(1)?,
                r.get(4)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn media_scope(&self, level: i64) -> Result<(i64, usize)> {
        Ok(self.read_lock().query_row(
            "SELECT COALESCE(MAX(id),0),count(*) FROM photos p WHERE missing=0 AND (
            NOT EXISTS(SELECT 1 FROM media_checks WHERE photo_id=p.id AND level>=?1)
            OR EXISTS(SELECT 1 FROM media_problems WHERE photo_id=p.id AND level<=?1))",
            [level],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub(crate) fn media_checked(&self, key: Key, path: &str, level: i64) -> Result<()> {
        self.lock().execute("INSERT INTO media_checks(photo_id,level)
            SELECT id,?5 FROM photos WHERE id=?1 AND size=?2 AND mod_time=?3 AND path=?4 AND missing=0
            AND NOT EXISTS(SELECT 1 FROM media_problems WHERE photo_id=?1 AND level<=?5)
            ON CONFLICT(photo_id) DO UPDATE SET level=max(level,excluded.level)",
            params![key.id,key.size,key.mtime,path,level])?;
        Ok(())
    }
}
