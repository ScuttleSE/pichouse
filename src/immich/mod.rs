//! Immich server integration for pichouse.
//!
//! This module connects to a remote Immich instance over HTTP. It reads
//! albums and assets and downloads thumbnails. The client is blocking. It runs
//! on a background thread, the same way the AI client runs. See
//! `src/ui/immich.rs` for the thread and channel wiring.

mod client;

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

pub use client::Client;

/// Write a new file at `dest` in two steps. The bytes go to a unique `.part`
/// file in the same folder. The `.part` file gets the final name only when
/// the write succeeds, and never replaces an existing file. The `.part` name
/// has no image extension, so a library scan cannot list it.
pub fn publish_new_file(
    dest: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let (part, mut f) = create_part_file(dest)?;
    let result = (|| {
        write(&mut f)?;
        f.sync_all()?;
        drop(f);
        publish_no_replace(&part, dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// Create a new `.part` file next to `dest`. Never open an existing file.
fn create_part_file(dest: &Path) -> io::Result<(PathBuf, File)> {
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for n in 0..1000 {
        let part = dest.with_file_name(format!("{name}.{}.{n}.part", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&part) {
            Ok(f) => return Ok((part, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "no free temporary file name"))
}

/// Move `part` to `dest` only when `dest` does not exist. Use `renameat2` on
/// Linux, then a hard link. A filesystem that supports neither returns
/// `Unsupported`.
fn publish_no_replace(part: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        match rename_no_replace(part, dest) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) => {}
        }
    }
    link_no_replace(part, dest)
}

/// Add `dest` as a second name for `part`, then remove `part`. A hard link
/// fails when `dest` exists.
fn link_no_replace(part: &Path, dest: &Path) -> io::Result<()> {
    match std::fs::hard_link(part, dest) {
        Ok(()) => std::fs::remove_file(part),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(e) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("the destination filesystem does not support a safe no-replace write: {e}"),
        )),
    }
}

#[cfg(target_os = "linux")]
fn rename_no_replace(part: &Path, dest: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(part.as_os_str().as_bytes())?;
    let to = CString::new(dest.as_os_str().as_bytes())?;
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::{link_no_replace, publish_new_file};
    #[cfg(target_os = "linux")]
    use super::rename_no_replace;
    use std::io::Write;
    use std::path::{Path, PathBuf};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pichouse-immich-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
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
        assert_eq!(names(&dir), vec!["a.jpg".to_string()]);

        publish_new_file(&dir.join("b.jpg"), |f| f.write_all(&b_bytes)).unwrap();
        assert_eq!(std::fs::read(dir.join("a.jpg")).unwrap(), a_bytes);
        assert_eq!(std::fs::read(dir.join("b.jpg")).unwrap(), b_bytes);
        assert_eq!(names(&dir), vec!["a.jpg".to_string(), "b.jpg".to_string()]);
    }

    #[test]
    fn publish_never_replaces_existing_file() {
        let dir = temp_dir("keep");
        let dest = dir.join("a.jpg");
        std::fs::write(&dest, b"original").unwrap();
        assert!(publish_new_file(&dest, |f| f.write_all(b"new")).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert_eq!(names(&dir), vec!["a.jpg".to_string()]);
    }

    #[test]
    fn existing_part_file_survives_success_and_failure() {
        let dir = temp_dir("partfile");
        let other = b"another transfer".to_vec();
        std::fs::write(dir.join("a.jpg.part"), &other).unwrap();

        publish_new_file(&dir.join("a.jpg"), |f| f.write_all(b"photo")).unwrap();
        assert_eq!(std::fs::read(dir.join("a.jpg.part")).unwrap(), other);

        let failed = publish_new_file(&dir.join("b.jpg"), |f| {
            f.write_all(b"partial")?;
            Err(std::io::Error::other("disk full"))
        });
        assert!(failed.is_err());
        assert_eq!(std::fs::read(dir.join("a.jpg.part")).unwrap(), other);
        assert_eq!(names(&dir), vec!["a.jpg".to_string(), "a.jpg.part".to_string()]);
    }

    #[test]
    fn link_publish_keeps_existing_destination() {
        let dir = temp_dir("link");
        let part = dir.join("x.part");
        let dest = dir.join("a.jpg");
        std::fs::write(&dest, b"original").unwrap();

        std::fs::write(&part, b"new").unwrap();
        let err = link_no_replace(&part, &dest).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");

        std::fs::remove_file(&dest).unwrap();
        link_no_replace(&part, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!part.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rename_publish_keeps_existing_destination() {
        let dir = temp_dir("rename");
        let part = dir.join("x.part");
        let dest = dir.join("a.jpg");
        std::fs::write(&dest, b"original").unwrap();

        std::fs::write(&part, b"new").unwrap();
        let err = rename_no_replace(&part, &dest).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(part.exists());

        std::fs::remove_file(&dest).unwrap();
        rename_no_replace(&part, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!part.exists());
    }
}
