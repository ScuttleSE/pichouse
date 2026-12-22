//! Immich server integration for pichouse.
//!
//! This module connects to a remote Immich instance over HTTP. It reads
//! albums and assets and downloads thumbnails. The client is blocking. It runs
//! on a background thread, the same way the AI client runs. See
//! `src/ui/immich.rs` for the thread and channel wiring.

mod client;

pub use client::Client;

/// Write a new file at `dest` in two steps. The bytes go to a `.part` file
/// first. The `.part` file gets the final name only when the write succeeds.
/// Existing files are never replaced. The `.part` file never has an image
/// extension, so a library scan cannot list it.
pub fn publish_new_file(
    dest: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = dest.with_file_name(format!("{name}.part"));
    let result = (|| {
        let mut f = std::fs::File::create(&part)?;
        write(&mut f)?;
        f.sync_all()?;
        drop(f);
        std::fs::hard_link(&part, dest)
    })();
    let _ = std::fs::remove_file(&part);
    result
}

/// Choose a path in `dir` for `filename`. Add a number if the name is taken.
fn unique_dest(dir: &str, filename: &str) -> std::path::PathBuf {
    let base = std::path::Path::new(dir).join(filename);
    if !base.exists() {
        return base;
    }
    let stem = std::path::Path::new(filename)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| filename.to_string());
    let ext = std::path::Path::new(filename)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..10000 {
        let cand = std::path::Path::new(dir).join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    base
}

/// Make a filesystem-safe folder name from an album name.
fn sanitize_folder_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if "/\\:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    cleaned.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::publish_new_file;
    use std::io::Write;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pichouse-immich-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn failed_download_leaves_no_photo_and_retry_completes() {
        let dir = temp_dir("download");
        let a_bytes = vec![7u8; 10_000];
        let b_bytes = vec![9u8; 10_000];

        publish_new_file(&dir.join("a.jpg"), |f| f.write_all(&a_bytes)).unwrap();
        let failed = publish_new_file(&dir.join("b.jpg"), |f| {
            f.write_all(&b_bytes[..4096])?;
            Err(std::io::Error::other("no space left on device"))
        });
        assert!(failed.is_err());

        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, vec!["a.jpg".to_string()]);

        publish_new_file(&dir.join("b.jpg"), |f| f.write_all(&b_bytes)).unwrap();
        assert_eq!(std::fs::read(dir.join("a.jpg")).unwrap(), a_bytes);
        assert_eq!(std::fs::read(dir.join("b.jpg")).unwrap(), b_bytes);
        assert!(!dir.join("b.jpg.part").exists());
    }

    #[test]
    fn publish_never_replaces_existing_file() {
        let dir = temp_dir("keep");
        let dest = dir.join("a.jpg");
        std::fs::write(&dest, b"original").unwrap();
        assert!(publish_new_file(&dest, |f| f.write_all(b"new")).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(!dir.join("a.jpg.part").exists());
    }
}
