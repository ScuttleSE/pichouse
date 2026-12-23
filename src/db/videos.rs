use super::{Library, Result};
use crate::prefs::KEY_DISCOVER_VIDEOS;
use pichouse_playback::VideoMetadata;
use rusqlite::{params, OptionalExtension};
use std::collections::HashMap;

impl Library {
    /// Read known durations in milliseconds. Skip the database for photo-only views.
    pub fn video_durations<'a>(
        &self,
        photos: impl Iterator<Item = &'a crate::model::Photo>,
    ) -> Result<HashMap<i64, i64>> {
        let ids: Vec<_> = photos.filter(|p| p.is_video).map(|p| p.id).collect();
        let mut durations = HashMap::new();
        for chunk in ids.chunks(900) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let conn = self.read_lock();
            let mut stmt = conn.prepare_cached(&format!(
                "SELECT photo_id, duration_ms FROM video_metadata
                 WHERE photo_id IN ({placeholders}) AND duration_ms >= 0"
            ))?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
            for row in rows {
                let (id, duration) = row?;
                durations.insert(id, duration);
            }
        }
        Ok(durations)
    }

    pub fn discover_videos(&self) -> bool {
        self.get_setting(KEY_DISCOVER_VIDEOS, "1")
            .is_ok_and(|v| v == "1")
    }

    pub fn set_discover_videos(&self, enabled: bool) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO settings(key,value) VALUES(?1,?2)",
            params![KEY_DISCOVER_VIDEOS, if enabled { "1" } else { "0" }],
        )?;
        if enabled {
            tx.execute_batch("DELETE FROM scan_dirs; DELETE FROM scan_state;")?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Use one worker per profile. Release the database lock before each probe.
    pub fn probe_videos(&self) -> Result<usize> {
        let mut count = 0;
        while self.discover_videos() {
            let next = self
                .read_lock()
                .query_row(
                    "SELECT id,path,size,mod_time FROM photos INDEXED BY pending_video
                 WHERE media_type = 1 AND missing = 0 AND scan_state = 0 ORDER BY id LIMIT 1",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((id, path, size, mtime)) = next else {
                break;
            };
            let result = pichouse_playback::probe(path.as_ref());
            if let Err(e) = &result {
                if e.downcast_ref::<std::io::Error>().is_some() {
                    log::warn!("Video metadata: {e:#}");
                    break;
                }
                log::debug!("Video {id}: {e}");
            }
            let failed = result.is_err();
            let error = result.as_ref().err().map(|e| format!("{e:#}"));
            let m: VideoMetadata = result.unwrap_or_default();
            let mut conn = self.lock();
            let tx = conn.transaction()?;
            if tx.execute(
                "UPDATE photos SET scan_state=2,width=?1,height=?2 WHERE id=?3 AND path=?4
                    AND size=?5 AND mod_time=?6 AND media_type=1 AND missing=0 AND scan_state=0",
                params![
                    m.width.unwrap_or_default(),
                    m.height.unwrap_or_default(),
                    id,
                    path,
                    size,
                    mtime
                ],
            )? == 0
            {
                continue;
            }
            tx.execute(
                "INSERT OR REPLACE INTO video_metadata
                (photo_id,duration_ms,width,height,rotation_cw,fps,video_codec,audio_codec,failed)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![
                    id,
                    m.duration_ms,
                    m.width,
                    m.height,
                    m.rotation_cw,
                    m.fps,
                    m.video_codec,
                    m.audio_codec,
                    failed
                ],
            )?;
            tx.commit()?;
            drop(conn);
            self.record_problem(super::problems::Key { id, size, mtime }, super::problems::Problem::Metadata, error.as_deref());
            count += 1;
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile::{reconcile_all, reconcile_one_dir};
    use std::{
        fs,
        sync::{atomic::AtomicBool, Arc},
    };

    #[test]
    #[ignore = "Requires ffprobe and the two test clips"]
    fn probe_once_per_file_version() {
        let source = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
        let base = std::env::temp_dir().join(format!("pichouse-probe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("videos");
        fs::create_dir_all(&root).unwrap();
        let clip = root.join("a.mp4");
        fs::copy(source.join("metadata-rotated.mp4"), &clip).unwrap();
        fs::write(root.join("bad.mkv"), b"broken").unwrap();
        let lib = Library::open_at(base.join("library.db")).unwrap();
        let scanner = crate::scan::Scanner::new(&lib);
        let cancel = Arc::new(AtomicBool::new(false));
        let n = scanner
            .scan_folder(&root, &cancel, &Default::default(), |_, _| {}, |_, _| {})
            .unwrap();
        assert_eq!(n, 2);
        assert_eq!(lib.probe_videos().unwrap(), 2);
        assert_eq!(lib.probe_videos().unwrap(), 0);
        let read = || {
            lib.read_lock().query_row("SELECT width, height, rotation_cw, duration_ms FROM video_metadata WHERE failed=0", [],
            |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,i64>(3)?))).unwrap()
        };
        assert_eq!(read(), (64, 96, Some(270), 250));
        assert_eq!(
            lib.read_lock()
                .query_row(
                    "SELECT count(*) FROM video_metadata WHERE failed=1 AND duration_ms IS NULL",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        fs::copy(source.join("metadata-test.mkv"), &clip).unwrap();
        assert_eq!(reconcile_one_dir(&lib, &root).updated.len(), 1);
        assert_eq!(lib.probe_videos().unwrap(), 1);
        assert_eq!(read().0, 96);
        assert_eq!(lib.probe_videos().unwrap(), 0);
        drop(lib);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn discover_additional_formats_once() {
        let base = std::env::temp_dir().join(format!("pichouse-formats-{}", std::process::id()));
        let root = base.join("clips");
        fs::create_dir_all(&root).unwrap();
        let db = base.join("library.db");
        let lib = Library::open_at(&db).unwrap();
        lib.add_library_folder(root.to_str().unwrap()).unwrap();
        for ext in ["Mov", "M4V", "webM", "mts", "M2TS", "AVI", "Wmv", "flV", "MPG", "Mpeg"] {
            fs::write(root.join(format!("clip.{ext}")), b"clip").unwrap();
        }
        fs::write(root.join("code.ts"), [b'x'; 600]).unwrap();
        let mut packets = [0; 564];
        for i in [0, 188, 376] {
            packets[i] = 0x47;
        }
        fs::write(root.join("video.TS"), packets).unwrap();
        lib.lock().execute("DELETE FROM settings WHERE key=?1", [crate::prefs::KEY_VIDEO_FORMATS_V3]).unwrap();
        lib.set_setting("migrate.video_formats_v2", "1").unwrap();
        lib.lock().execute("INSERT INTO scan_dirs VALUES(?1,123)", [root.to_str().unwrap()]).unwrap();
        drop(lib);
        let lib = Library::open_at(&db).unwrap();
        assert!(lib.scan_dirs().unwrap().is_empty());
        let added = reconcile_all(&lib, &Arc::new(AtomicBool::new(false))).added;
        assert_eq!(added.len(), 11);
        for id in added {
            assert!(lib.photo_by_id(id).unwrap().unwrap().is_video);
        }
        assert!(!reconcile_one_dir(&lib, &root).changed());
        let cache = lib.scan_dirs().unwrap();
        assert!(!cache.is_empty());
        drop(lib);
        let lib = Library::open_at(&db).unwrap();
        assert_eq!(lib.scan_dirs().unwrap(), cache);
        lib.set_discover_videos(false).unwrap();
        fs::write(root.join("extra.mov"), b"clip").unwrap();
        assert!(!reconcile_one_dir(&lib, &root).changed());
        lib.set_discover_videos(true).unwrap();
        assert_eq!(reconcile_one_dir(&lib, &root).added.len(), 1);
        drop(lib);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[ignore = "Gitea generates the video samples with FFmpeg"]
    fn additional_format_playback() {
        use pichouse_playback as player;
        use std::time::Duration;
        let dir = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
        let lib = Library::open_at(dir.join("library.db")).unwrap();
        let scanner = crate::scan::Scanner::new(&lib);
        let cancel = Arc::new(AtomicBool::new(false));
        let count = scanner.scan_folder(&dir, &cancel, &Default::default(), |_, _| {}, |_, _| {}).unwrap();
        let clips = ["clip.mov", "clip.m4v", "clip.webm", "clip.mts", "clip.m2ts", "clip.ts",
            "clip.avi", "mjpeg.avi", "clip.wmv", "clip.mpg", "clip.mpeg", "clip.flv", "avc.flv", "silent.avi"];
        assert_eq!(count, clips.len());
        assert_eq!(lib.probe_videos().unwrap(), clips.len());
        assert_eq!(lib.probe_videos().unwrap(), 0);
        for name in clips {
            eprintln!("Check {name}");
            let path = dir.join(name);
            let ext = path.extension().unwrap().to_str().unwrap();
            let m = player::probe(&path).unwrap();
            assert_eq!((m.width, m.height), (Some(320), Some(192)));
            assert!(m.duration_ms.unwrap() >= 3900);
            assert_eq!(m.audio_codec.is_some(), name != "silent.avi");
            if ext == "mov" {
                assert_eq!(m.rotation_cw, Some(270));
            }
            let poster = player::poster(&path, || false).unwrap();
            assert_eq!(poster.bgra.len(), 320 * 192 * 4);
            let mut preview = player::open(path.clone(), player::Config {
                disable_audio: true, ..Default::default()
            }).unwrap();
            assert!(preview.status().seekable);
            let frame = player::frame_at(preview.as_mut(), Duration::from_secs(2), || false).unwrap();
            let selected = player::selected_frame(&path, frame.pts, None, || false).unwrap();
            assert_eq!(selected.size(), frame.size());
            if player::legacy_extension(ext) {
                assert!(preview.status().decoder.unwrap().starts_with("ffmpeg-"));
                assert!(!preview.status().audio_active);
                assert_eq!(selected.pts, frame.pts);
                assert!(selected.bgra == frame.bgra, "Different pixels for {name}");
                let small = player::selected_frame(&path, frame.pts, Some((160, 96)), || false).unwrap();
                assert_eq!(small.size(), (160, 96));
                assert!(player::frame_at(preview.as_mut(), Duration::ZERO, || true).is_err());
                let earlier = player::frame_at(preview.as_mut(), Duration::from_secs(1), || false).unwrap();
                assert!(earlier.pts < frame.pts);
            }
        }
    }

    #[test]
    fn migrate_twice_and_discover_existing_videos() {
        let base = std::env::temp_dir().join(format!("pichouse-video-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("mixed");
        let sub = root.join("videos");
        fs::create_dir_all(&sub).unwrap();
        let photo = root.join("a.png");
        fs::write(&photo, b"photo").unwrap();
        let clip = root.join("clip.MP4");
        fs::write(&clip, b"broken").unwrap();
        fs::write(sub.join("silent.MkV"), b"broken").unwrap();
        let db = base.join("library.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(include_str!("schema.sql")).unwrap();
        conn.execute_batch(
            "DROP TABLE video_metadata; ALTER TABLE photos DROP COLUMN media_type;
            INSERT INTO settings VALUES('example','saved');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders VALUES(1,?1,'mixed',0,0)",
            [root.to_str().unwrap()],
        )
        .unwrap();
        conn.execute("INSERT INTO photos(id,folder_id,path,filename,size,mod_time,hash,scan_state) VALUES(42,1,?1,'a.png',5,0,'original',2)",[photo.to_str().unwrap()]).unwrap();
        conn.execute(
            "INSERT INTO scan_dirs VALUES(?1,123)",
            [root.to_str().unwrap()],
        )
        .unwrap();
        drop(conn);
        for _ in 0..2 {
            let lib = Library::open_at(&db).unwrap();
            assert!(lib.scan_dirs().unwrap().is_empty());
            assert_eq!(lib.get_setting("example", "").unwrap(), "saved");
            let p = lib.photo_by_id(42).unwrap().unwrap();
            assert!(!p.is_video);
            assert_eq!(p.hash, "original");
        }
        let lib = Library::open_at(&db).unwrap();
        lib.add_library_folder(root.to_str().unwrap()).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let added = reconcile_all(&lib, &cancel).added;
        assert_eq!(added.len(), 2);
        assert!(!reconcile_all(&lib, &cancel).changed());
        let id = added
            .into_iter()
            .find(|id| lib.photo_by_id(*id).unwrap().unwrap().filename == "clip.MP4")
            .unwrap();
        let v = lib.photo_by_id(id).unwrap().unwrap();
        assert!(v.is_video && v.hash.is_empty());
        assert!(lib.photos_needing_enrichment(None).unwrap().is_empty());
        assert_eq!(lib.photos_needing_tags(0, true).unwrap(), vec![42]);
        assert_eq!(lib.photos_in_folders(&[1]).unwrap().len(), 1);
        lib.lock()
            .execute_batch("UPDATE photos SET scan_state=2 WHERE media_type=1;")
            .unwrap();
        assert_eq!(lib.photos_needing_face_scan(100).unwrap(), vec![42]);
        assert_eq!(lib.photos_needing_style_face_scan(100).unwrap(), vec![42]);
        lib.lock()
            .execute(
                "INSERT INTO video_metadata(photo_id,duration_ms) VALUES(?1,100)",
                [id],
            )
            .unwrap();
        let photo = lib.photo_by_id(42).unwrap().unwrap();
        assert!(lib.video_durations([&photo].into_iter()).unwrap().is_empty());
        let pending = crate::model::Photo { id: -1, is_video: true, ..Default::default() };
        let items = std::iter::repeat_n(&pending, 900).chain([&photo, &v]);
        assert_eq!(lib.video_durations(items).unwrap(), HashMap::from([(id, 100)]));
        lib.set_discover_videos(false).unwrap();
        fs::remove_file(&clip).unwrap();
        fs::write(root.join("other.mkv"), b"broken").unwrap();
        assert!(!reconcile_one_dir(&lib, &root).changed());
        assert!(!reconcile_all(&lib, &cancel).changed());
        lib.set_discover_videos(true).unwrap();
        let r = reconcile_all(&lib, &cancel);
        assert_eq!((r.missing, r.added.len()), (1, 1));
        fs::write(&clip, b"changed clip").unwrap();
        let r = reconcile_one_dir(&lib, &root);
        assert_eq!(r.reappeared, 1);
        assert_eq!(r.updated, vec![id]);
        assert!(lib.video_durations([&v].into_iter()).unwrap().is_empty());
        assert_eq!(
            lib.lock()
                .query_row("SELECT count(*) FROM video_metadata", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(lib);
        fs::remove_dir_all(base).unwrap();
    }
}
