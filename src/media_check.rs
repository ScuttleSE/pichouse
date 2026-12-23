//! One worker checks local files in small batches. Never hold a database lock during file access.
use crate::{
    db::{
        problems::{Key, Problem},
        Library,
    },
    thumb,
};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::UNIX_EPOCH,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Quick,
    Full,
}

pub fn run(
    lib: &Library,
    mode: Mode,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize, &str),
) -> Result<usize, String> {
    let full = mode == Mode::Full;
    let level = if full { 2 } else { 1 };
    let cancelled = || cancel.load(Ordering::Relaxed);
    let (end, total) = lib.media_scope(level).map_err(|e| e.to_string())?;
    let mut after = 0;
    let mut done = 0;
    while after < end && !cancelled() {
        let batch = lib
            .media_batch(after, end, level)
            .map_err(|e| e.to_string())?;
        if batch.is_empty() {
            break;
        }
        for (key, name, video) in batch {
            if cancelled() {
                break;
            }
            after = key.id;
            let path = Path::new(&name);
            progress(
                done,
                total,
                path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
            );
            if cancelled() {
                break;
            }
            let save = |kind, depth, error: Option<&str>| {
                lib.save_problem(key, kind, depth, error)
                    .map_err(|e| e.to_string())
            };
            match current(path, key) {
                Ok(false) => continue,
                Err(e) => {
                    if !cancelled() {
                        save(Problem::Read, 1, Some(&e.to_string()))?;
                        done += 1;
                    }
                    continue;
                }
                Ok(true) => {}
            }
            if video {
                let (poster, _) = lib.video_positions(key).map_err(|e| e.to_string())?;
                let results = pichouse_playback::verify::check(path, full, poster, cancelled)?;
                if cancelled() {
                    break;
                }
                if !current(path, key).unwrap_or(false) {
                    continue;
                }
                save(Problem::Read, 1, None)?;
                save(Problem::Metadata, 1, results.metadata.as_deref())?;
                save(Problem::Video, 1, results.playback.as_deref())?;
                save(Problem::Thumbnail, 1, results.thumbnail.as_deref())?;
                if full {
                    save(Problem::Video, 2, results.full.as_deref())?;
                }
            } else {
                let result = thumb::encode_for_ai(path, 0, 160);
                if cancelled() {
                    break;
                }
                if !current(path, key).unwrap_or(false) {
                    continue;
                }
                match result {
                    Ok(_) => {
                        for kind in [Problem::Read, Problem::Image, Problem::Thumbnail] {
                            save(kind, 1, None)?;
                        }
                    }
                    Err(error) => {
                        let kind = image_error(&error);
                        if kind != Problem::Read {
                            save(Problem::Read, 1, None)?;
                        }
                        save(kind, 1, Some(&error.to_string()))?;
                    }
                }
            }
            lib.media_checked(key, &name, if video { level } else { 2 })
                .map_err(|e| e.to_string())?;
            done += 1;
        }
    }
    Ok(done)
}

fn current(path: &Path, key: Key) -> std::io::Result<bool> {
    let meta = std::fs::File::open(path)?.metadata()?;
    Ok(meta.is_file()
        && meta.len() as i64 == key.size
        && meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
            == key.mtime)
}

pub fn image_error(error: &thumb::Error) -> Problem {
    match error {
        thumb::Error::Image(image::ImageError::IoError(e))
            if e.kind() != std::io::ErrorKind::UnexpectedEof =>
        {
            Problem::Read
        }
        thumb::Error::Image(_) => Problem::Image,
        _ => Problem::Thumbnail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconcile::reconcile_one_dir;
    use std::fs;

    #[test]
    fn problem_categories_retry_and_replacement() {
        let base = std::env::temp_dir().join(format!("media-check-{}", std::process::id()));
        let folder = base.join("photos");
        fs::create_dir_all(&folder).unwrap();
        let damaged = folder.join("bad.jpg");
        fs::write(&damaged, b"broken JPEG").unwrap();
        image::RgbImage::new(32, 32)
            .save(folder.join("ok.png"))
            .unwrap();
        let db = base.join("library.db");
        let lib = Library::open_at(&db).unwrap();
        lib.add_library_folder(folder.to_str().unwrap()).unwrap();
        assert_eq!(reconcile_one_dir(&lib, &folder).added.len(), 2);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        assert_eq!(
            run(&lib, Mode::Quick, &cancel, |_, _, _| cancel
                .store(true, Ordering::Relaxed))
            .unwrap(),
            0
        );
        cancel.store(false, Ordering::Relaxed);
        let changes = lib.watch_problems();
        assert_eq!(run(&lib, Mode::Quick, &cancel, |_, _, _| {}).unwrap(), 2);
        changes.try_recv().unwrap();
        assert_eq!(lib.problem_counts().unwrap(), [1, 0, 1, 0, 0, 0]);
        let bad = lib.problem_files(Some(Problem::Image)).unwrap().remove(0);
        assert_eq!(bad.filename, "bad.jpg");
        let key = Key::from(&bad);
        lib.record_problem(key, Problem::Thumbnail, Some("Thumbnail failed"));
        assert_eq!(lib.problem_counts().unwrap(), [1, 0, 1, 0, 1, 0]);
        assert_eq!(lib.problem_files(None).unwrap().len(), 1);
        assert_eq!(lib.problem_details(key.id).unwrap().len(), 2);
        lib.set_photo_missing(key.id, true).unwrap();
        assert!(lib.problem_files(None).unwrap().is_empty());
        assert_eq!(lib.problem_counts().unwrap()[0], 0);
        lib.set_photo_missing(key.id, false).unwrap();
        drop(lib);
        let lib = Library::open_at(&db).unwrap();
        assert_eq!(run(&lib, Mode::Full, &cancel, |_, _, _| {}).unwrap(), 1);
        assert_eq!(fs::read(&damaged).unwrap(), b"broken JPEG");
        image::RgbImage::new(32, 32).save(&damaged).unwrap();
        let full = crate::reconcile::reconcile_all_with(&lib, &cancel, true);
        assert_eq!(full.updated, vec![key.id]);
        lib.record_problem(key, Problem::Image, Some("Late error"));
        assert_eq!(lib.problem_counts().unwrap()[0], 0);
        assert_eq!(run(&lib, Mode::Quick, &cancel, |_, _, _| {}).unwrap(), 1);
        assert_eq!(run(&lib, Mode::Quick, &cancel, |_, _, _| {}).unwrap(), 0);
        drop(lib);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    #[ignore = "Gitea supplies local video samples"]
    fn verify_media_streams() {
        let base = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
        let folder = base.join("verify");
        fs::create_dir_all(&folder).unwrap();
        fs::copy(base.join("clip.avi"), folder.join("clip.avi")).unwrap();
        fs::copy(base.join("clip.webm"), folder.join("clip.webm")).unwrap();
        fs::write(folder.join("bad.mp4"), b"not a video").unwrap();
        let lib = Library::open_at(base.join("verify.db")).unwrap();
        assert_eq!(reconcile_one_dir(&lib, &folder).added.len(), 3);
        lib.probe_videos().unwrap();
        assert_eq!(lib.problem_files(Some(Problem::Metadata)).unwrap().len(), 1);
        let cancel = AtomicBool::new(false);
        let check = |mode| run(&lib, mode, &cancel, |_, _, _| {}).unwrap();
        assert_eq!(check(Mode::Quick), 3);
        assert_eq!(lib.problem_counts().unwrap(), [1, 1, 0, 1, 1, 0]);
        assert_eq!(check(Mode::Quick), 1);
        assert_eq!(check(Mode::Full), 3);
        assert_eq!(lib.problem_counts().unwrap(), [1, 1, 0, 1, 1, 0]);
        let bad = lib.problem_files(Some(Problem::Video)).unwrap().remove(0);
        assert_eq!(bad.filename, "bad.mp4");
        let key = Key::from(&bad);
        lib.record_problem(key, Problem::Video, None);
        assert_eq!(lib.problem_files(Some(Problem::Video)).unwrap().len(), 1);
        assert!(lib
            .problem_details(key.id)
            .unwrap()
            .iter()
            .any(|s| s.contains("full check")));
        assert_eq!(check(Mode::Full), 1);
    }
}
