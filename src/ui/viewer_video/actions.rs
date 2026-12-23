use super::*;
use std::{fs, io::Write, path::Path, time::UNIX_EPOCH};

fn resume_time(ms: i64, duration: Option<Duration>) -> Option<Duration> {
    let time = Duration::from_millis(ms.try_into().ok()?);
    (time >= Duration::from_secs(1) && time < duration?).then_some(time)
}

impl Request {
    pub(super) fn offer_resume(&self, lib: &Library, player: &dyn Playback) -> Result<(), String> {
        let Some(ms) = lib.video_positions(self.key).map_err(|e| e.to_string())?.1 else {
            return Ok(());
        };
        let status = player.status();
        if !status.seekable || status.duration.is_none() {
            return Ok(());
        }
        let Some(time) = resume_time(ms, status.duration) else {
            let _ = lib.set_video_resume(self.key, None);
            return Ok(());
        };
        player.command(Command::Pause);
        self.pending.lock().unwrap().playing = None;
        let _ = self.frames.force_send(Ok(Presentation {
            generation: 0,
            image: None,
            progress: Progress {
                resume: Some(time),
                state: State::Paused,
                seekable: true,
                duration: status.duration,
                ..Default::default()
            },
        }));
        while !self.frames.is_closed() && self.pending.lock().unwrap().playing.is_none() {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

// The playback worker writes the final position before it opens the next file.
pub(super) struct History<'a> {
    lib: Option<&'a Library>,
    key: Key,
    dirty: bool,
    position: Option<i64>,
    last: Instant,
    ended: bool,
}

impl<'a> History<'a> {
    pub fn new(lib: Option<&'a Library>, key: Key) -> Self {
        Self {
            lib,
            key,
            dirty: false,
            position: None,
            last: Instant::now(),
            ended: false,
        }
    }

    pub fn update(&mut self, status: &pichouse_playback::Status, pts: Option<Duration>) {
        if status.state == State::Ended {
            if !self.ended {
                self.ended = true;
                self.position = None;
                self.dirty = true;
                self.flush();
            }
            return;
        }
        if !status.seekable
            || status.duration.is_none()
            || !matches!(status.state, State::Playing | State::Paused)
        {
            return;
        }
        let Some(pts) = pts else { return };
        self.ended = false;
        let ms = pts.as_millis() as i64;
        if self.position != Some(ms) {
            self.position = Some(ms);
            self.dirty = true;
        }
        if status.state == State::Paused || self.last.elapsed() >= Duration::from_secs(5) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        self.last = Instant::now();
        if let Some(lib) = self.lib {
            if let Err(e) = lib.set_video_resume(self.key, self.position.filter(|ms| *ms >= 1000)) {
                log::warn!("Cannot save the video position: {e}");
            }
        }
    }
}

impl Drop for History<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

fn encode(frame: &Frame, rotation: i32) -> Result<Vec<u8>, String> {
    let mut rgba = pixels(frame, rotation)?;
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let mut bytes = std::io::Cursor::new(Vec::new());
    rgba.write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(bytes.into_inner())
}

fn write_photo(
    lib: &Library,
    folder_id: i64,
    source: &Path,
    pts: Duration,
    bytes: &[u8],
) -> Result<(String, i64), String> {
    let stem = source
        .file_stem()
        .ok_or("Invalid file name")?
        .to_string_lossy();
    for n in 0..10000 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let filename = format!("{stem}-frame-{}ms{suffix}.png", pts.as_millis());
        let path = source.with_file_name(&filename);
        let mut file = match fs::File::create_new(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
            let _ = fs::remove_file(&path);
            return Err(e.to_string());
        }
        let meta = file.metadata().map_err(|e| e.to_string())?;
        let modified = meta
            .modified()
            .map_err(|e| e.to_string())?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let id = lib
            .upsert_photo_structure(&Photo {
                folder_id,
                path: path.to_string_lossy().into_owned(),
                filename: filename.clone(),
                size: meta.len() as i64,
                mod_time: modified.as_secs() as i64,
                ..Default::default()
            })
            .map_err(|e| format!("Saved {filename}. Cannot index it: {e}"))?;
        return Ok((filename, id));
    }
    Err("No file name available".into())
}

fn save(lib: &Library, key: Key, folder: i64, pts: Duration) -> Result<(String, i64), String> {
    let source = lib
        .poster_source(key)
        .map_err(|e| e.to_string())?
        .ok_or("Video changed")?;
    let path = Path::new(&source.0);
    let frame =
        pichouse_playback::selected_frame(path, pts, None, || false).map_err(|e| e.to_string())?;
    let bytes = encode(&frame, source.1)?;
    if lib.poster_source(key).map_err(|e| e.to_string())?.as_ref() != Some(&source) {
        return Err("Video changed".into());
    }
    write_photo(lib, folder, path, pts, &bytes)
}

impl Video {
    pub(super) fn frame_action(&mut self, action: &str, cx: &mut Context<Self>) {
        let Some(pts) = self.controls.progress.pts else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = Some("Saving…".into());
        cx.notify();
        let key = self.key;
        let folder = self.folder_id;
        let lib = self.shared.lib.clone();
        let poster = (action != "save-frame").then(|| {
            let choice = (action == "choose-poster").then_some(pts.as_micros() as i64);
            self.shared.videos.choose(key, choice)
        });
        cx.spawn(async move |this, cx| {
            let result = if let Some(rx) = poster {
                rx.recv()
                    .await
                    .unwrap_or_else(|_| Err("Thumbnail worker unavailable".into()))
                    .map(|_| ("Thumbnail updated".to_owned(), None))
            } else {
                cx.background_executor()
                    .spawn(async move { save(&lib, key, folder, pts) })
                    .await
                    .map(|(name, id)| (format!("Saved {name}"), Some(id)))
            };
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.controls.last_input = Instant::now();
                v.notice = Some(match result {
                    Ok((message, id)) => {
                        if let Some(id) = id {
                            cx.emit(VideoEvent::SavedFrame(id));
                        }
                        message
                    }
                    Err(e) => e,
                });
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        encode, fs, resume_time, save, write_photo, Duration, Frame, History, Key, Library, State,
    };
    use pichouse::{
        model::{Folder, Photo},
        reconcile::reconcile_one_dir,
    };

    #[test]
    fn resume_bounds() {
        let end = Some(Duration::from_secs(10));
        for ms in [-1, 0, 999, 10000, 10001, i64::MAX] {
            assert_eq!(resume_time(ms, end), None);
        }
        assert_eq!(resume_time(1000, None), None);
        assert_eq!(resume_time(4321, end), Some(Duration::from_millis(4321)));
    }

    #[test]
    fn profile_positions_and_replacement() {
        let dir = std::env::temp_dir().join(format!("pichouse-history-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let create = |name: &str| {
            let lib = Library::open_at(dir.join(name)).unwrap();
            let folder_id = lib
                .upsert_folder(&Folder {
                    path: dir.to_string_lossy().into_owned(),
                    ..Default::default()
                })
                .unwrap();
            let p = Photo {
                folder_id,
                path: dir.join("a.mp4").to_string_lossy().into_owned(),
                filename: "a.mp4".into(),
                is_video: true,
                size: 12,
                mod_time: 34,
                ..Default::default()
            };
            let id = lib.upsert_photo_structure(&p).unwrap();
            (
                lib,
                p,
                Key {
                    id,
                    size: 12,
                    mtime: 34,
                },
            )
        };
        let (lib, mut p, key) = create("a.db");
        let (other, _, other_key) = create("b.db");
        assert!(lib.set_video_poster(key, Some(3123456)).unwrap());
        let mut status = pichouse_playback::Status {
            state: State::Playing,
            seekable: true,
            duration: Some(Duration::from_secs(10)),
            ..Default::default()
        };
        {
            let mut history = History::new(Some(&lib), key);
            history.update(&status, Some(Duration::from_millis(2300)));
        }
        drop(lib);
        let lib = Library::open_at(dir.join("a.db")).unwrap();
        assert_eq!(
            lib.video_positions(key).unwrap(),
            (Some(3123456), Some(2300))
        );
        assert_eq!(other.video_positions(other_key).unwrap(), (None, None));
        status.state = State::Ended;
        History::new(Some(&lib), key).update(&status, None);
        assert_eq!(lib.video_positions(key).unwrap(), (Some(3123456), None));
        assert!(lib.set_video_resume(key, Some(4000)).unwrap());
        p.size += 1;
        lib.upsert_photo_structure(&p).unwrap();
        assert!(!lib.set_video_resume(key, Some(5000)).unwrap());
        assert!(!lib.set_video_poster(key, Some(1)).unwrap());
        assert_eq!(
            lib.video_positions(Key {
                size: p.size,
                ..key
            })
            .unwrap(),
            (None, None)
        );
        drop((lib, other));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn png_rotation_color_collision_and_index() {
        let frame = Frame {
            width: 2,
            height: 1,
            bgra: [1, 2, 3, 255, 4, 5, 6, 255].into(),
            pts: Duration::from_secs(5),
        };
        let bytes = encode(&frame, 90).unwrap();
        let img = image::load_from_memory(&bytes).unwrap().into_rgba8();
        assert_eq!(img.dimensions(), (1, 2));
        assert_eq!(img.as_raw(), &[3, 2, 1, 255, 6, 5, 4, 255]);
        let dir = std::env::temp_dir().join(format!("pichouse-collision-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = Library::open_at(dir.join("library.db")).unwrap();
        let source = dir.join("clip.mkv");
        fs::write(&source, b"source").unwrap();
        let id = reconcile_one_dir(&lib, &dir).added[0];
        let folder = lib.photo_by_id(id).unwrap().unwrap().folder_id;
        let (first, a) = write_photo(&lib, folder, &source, frame.pts, &bytes).unwrap();
        let (second, b) = write_photo(
            &lib,
            folder,
            &source,
            frame.pts,
            &encode(&frame, 0).unwrap(),
        )
        .unwrap();
        assert_ne!(first, second);
        assert_ne!(a, b);
        assert_eq!(fs::read(dir.join(first)).unwrap(), bytes);
        assert!(reconcile_one_dir(&lib, &dir).added.is_empty());
        assert_eq!(lib.photos_in_folder(folder).unwrap().len(), 3);
        drop(lib);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "Set PICHOUSE_VIEWER_CLIP to a local video"]
    fn export_local_video() {
        let dir = std::env::temp_dir().join(format!("pichouse-frame-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = Library::open_at(dir.join("library.db")).unwrap();
        fs::copy(
            std::env::var_os("PICHOUSE_VIEWER_CLIP").unwrap(),
            dir.join("clip.mp4"),
        )
        .unwrap();
        let id = reconcile_one_dir(&lib, &dir).added[0];
        lib.probe_videos().unwrap();
        let p = lib.photo_by_id(id).unwrap().unwrap();
        let key = Key {
            id,
            size: p.size,
            mtime: p.mod_time,
        };
        let (_, rotation) = lib.poster_source(key).unwrap().unwrap();
        let (name, photo) = save(&lib, key, p.folder_id, Duration::from_secs(2)).unwrap();
        let size = image::image_dimensions(dir.join(name)).unwrap();
        if pichouse_playback::ENGINE != "Test player" {
            let (w, h) = (p.width as u32, p.height as u32);
            assert_eq!(
                size,
                if matches!(rotation, 90 | 270) {
                    (h, w)
                } else {
                    (w, h)
                }
            );
        }
        assert!(!lib.photo_by_id(photo).unwrap().unwrap().is_video);
        assert!(reconcile_one_dir(&lib, &dir).added.is_empty());
        drop(lib);
        fs::remove_dir_all(dir).unwrap();
    }
}
