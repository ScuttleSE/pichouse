//! Duplicate image finder engine.
//!
//! The engine groups photos that are the same picture. It uses two signals:
//!
//! * the SHA-256 content hash for byte-identical files (exact duplicates), and
//! * a 64-bit dHash for visually similar files (near-duplicates), matched by a
//!   Hamming-distance threshold.
//!
//! Each group names a "keep" photo. The keep photo is the best copy by a
//! quality ranking. Every other photo in the group is a delete candidate.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::db::Library;
use crate::model::Photo;

const HASH_BATCH: usize = 256;

/// The block index is used only for this many hashes or more, and only up to
/// this threshold. A larger threshold gives blocks that are too narrow to
/// filter well.
const INDEX_MIN_PHOTOS: usize = 2000;
const INDEX_MAX_THRESHOLD: u32 = 10;

/// Normalise a photo-id pair to `(low, high)` so a banned pair is order
/// independent. Used as the key in the banned-pair set.
pub fn norm_pair(a: i64, b: i64) -> (i64, i64) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// The problems that `fill_hashes` found.
#[derive(Debug, Default, PartialEq)]
pub struct HashReport {
    /// Files that could not be read.
    pub unreadable: usize,
    /// Readable files that the similarity comparison skips, because the image
    /// could not be decoded.
    pub undecodable: usize,
    /// At least one batch of hashes was not saved.
    pub save_failed: bool,
}

impl HashReport {
    /// Text to add to the final status. Empty if there was no problem.
    pub fn note(&self) -> String {
        let mut out = String::new();
        if self.unreadable > 0 {
            out.push_str(&format!(" {} files could not be read.", self.unreadable));
        }
        if self.undecodable > 0 {
            out.push_str(&format!(
                " {} images could not be decoded for the similarity comparison.",
                self.undecodable
            ));
        }
        if self.save_failed {
            out.push_str(" Some hashes could not be saved.");
        }
        out
    }
}

/// Compute and store the hashes that the photos do not have yet. A `threshold`
/// of `0` needs only content hashes, so no image is decoded. `progress` gets
/// `(done, total)`. Removes from `photos` each file that changed during the
/// run, because its new hashes do not describe it. Stops early if `cancel` is
/// set.
pub fn fill_hashes(
    lib: &Library,
    photos: &mut Vec<Photo>,
    threshold: u32,
    cancel: &AtomicBool,
    progress: impl FnMut(usize, usize),
) -> HashReport {
    fill_hashes_with(
        lib,
        photos,
        threshold,
        cancel,
        progress,
        crate::scan::hash_file,
        crate::phash::dhash_file,
    )
}

fn fill_hashes_with(
    lib: &Library,
    photos: &mut Vec<Photo>,
    threshold: u32,
    cancel: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
    mut content_hash: impl FnMut(&Path) -> std::io::Result<String>,
    mut perceptual_hash: impl FnMut(&Path, i32) -> Result<u64, crate::thumb::Error>,
) -> HashReport {
    let need: Vec<usize> = photos
        .iter()
        .enumerate()
        .filter(|(_, p)| p.hash.is_empty() || (threshold > 0 && p.phash == 0))
        .map(|(i, _)| i)
        .collect();
    let mut report = HashReport::default();
    // Indices of the photos whose new hash is not saved yet.
    let mut hashes: Vec<usize> = Vec::new();
    let mut phashes: Vec<usize> = Vec::new();
    let mut changed: HashSet<usize> = HashSet::new();
    for (done, &i) in need.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if done % 16 == 0 {
            progress(done + 1, need.len());
        }
        let p = &mut photos[i];
        let path = Path::new(&p.path);
        if p.hash.is_empty() {
            match content_hash(path) {
                Ok(h) => {
                    p.hash = h;
                    hashes.push(i);
                }
                Err(e) => {
                    log::warn!("hash {}: {e}", p.path);
                    report.unreadable += 1;
                    continue;
                }
            }
        }
        if threshold > 0 && p.phash == 0 {
            match perceptual_hash(path, p.orientation) {
                Ok(0) => {}
                Ok(ph) => {
                    p.phash = ph;
                    phashes.push(i);
                }
                Err(e) => {
                    log::warn!("decode {}: {e}", p.path);
                    // The content hash can be cached, so the read can fail here.
                    if std::fs::File::open(path).is_ok() {
                        report.undecodable += 1;
                    } else {
                        report.unreadable += 1;
                    }
                }
            }
        }
        if hashes.len() >= HASH_BATCH {
            save_batch(lib, photos, &mut hashes, false, &mut changed, &mut report);
        }
        if phashes.len() >= HASH_BATCH {
            save_batch(lib, photos, &mut phashes, true, &mut changed, &mut report);
        }
    }
    save_batch(lib, photos, &mut hashes, false, &mut changed, &mut report);
    save_batch(lib, photos, &mut phashes, true, &mut changed, &mut report);
    let mut i = 0;
    photos.retain(|_| {
        i += 1;
        !changed.contains(&(i - 1))
    });
    report
}

/// Save one batch and empty it. A row that indexing filled first for the same
/// file version gives its value to the photo. A changed file goes to `changed`.
fn save_batch(
    lib: &Library,
    photos: &mut [Photo],
    batch: &mut Vec<usize>,
    perceptual: bool,
    changed: &mut HashSet<usize>,
    report: &mut HashReport,
) {
    if batch.is_empty() {
        return;
    }
    let rows: Vec<&Photo> = batch.iter().map(|&i| &photos[i]).collect();
    let saved = if perceptual {
        lib.set_photo_phashes(&rows)
    } else {
        lib.set_photo_hashes(&rows)
    };
    match saved {
        Ok(skipped) => {
            let skipped: HashMap<i64, Option<Photo>> = skipped.into_iter().collect();
            for &i in batch.iter() {
                let p = &mut photos[i];
                let Some(current) = skipped.get(&p.id) else {
                    continue;
                };
                match current {
                    Some(c)
                        if c.path == p.path && c.size == p.size && c.mod_time == p.mod_time =>
                    {
                        if perceptual {
                            p.phash = c.phash;
                        } else {
                            p.hash = c.hash.clone();
                        }
                    }
                    _ => {
                        changed.insert(i);
                    }
                }
            }
        }
        Err(e) => {
            log::warn!("save hashes: {e}");
            report.save_failed = true;
        }
    }
    batch.clear();
}

/// A group of photos that are the same picture. `keep_id` is the id of the best
/// copy to keep. All other photos are delete candidates.
#[derive(Debug, Clone)]
pub struct DupGroup {
    pub photos: Vec<Photo>,
    pub keep_id: i64,
}

/// Format-quality rank. A higher number is a more preferred (more lossless)
/// format. Unknown extensions get the lowest rank.
fn format_rank(filename: &str) -> u8 {
    let ext = filename
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "tif" | "tiff" | "bmp" => 3,
        "webp" => 2,
        "jpg" | "jpeg" => 1,
        _ => 0,
    }
}

/// Choose the "keep" photo of a group. Better means, in order: larger pixel
/// area, then more lossless format, then larger file size, then older
/// `added_at`, then lower id. The comparison is total, so ties break the same
/// way every run.
fn choose_keep(photos: &[Photo]) -> i64 {
    photos
        .iter()
        .max_by(|a, b| {
            let area_a = (a.width as i64) * (a.height as i64);
            let area_b = (b.width as i64) * (b.height as i64);
            area_a
                .cmp(&area_b)
                .then(format_rank(&a.filename).cmp(&format_rank(&b.filename)))
                .then(a.size.cmp(&b.size))
                .then(b.added_at.cmp(&a.added_at)) // older added_at wins
                .then(b.id.cmp(&a.id)) // lower id wins
        })
        .map(|p| p.id)
        .unwrap_or(0)
}

/// A simple union-find over vector indices, used to merge near-duplicate pairs
/// into connected groups.
struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        UnionFind {
            parent: (0..n).collect(),
        }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[ra] = rb;
        }
    }
}

/// Call `visit` for each pair within `threshold`, by a compare of every pair.
/// `hashed` holds (photo index, hash). Returns the number of full compares.
fn near_pairs_all(
    hashed: &[(usize, u64)],
    threshold: u32,
    cancel: &AtomicBool,
    mut visit: impl FnMut(usize, usize),
) -> u64 {
    let mut compared = 0;
    for (n, &(i, hi)) in hashed.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        for &(j, hj) in &hashed[n + 1..] {
            compared += 1;
            if crate::phash::hamming(hi, hj) <= threshold {
                visit(i, j);
            }
        }
    }
    compared
}

/// Same result as `near_pairs_all` with fewer compares. The hash is split into
/// `threshold + 1` blocks. Two hashes within `threshold` differ in at most
/// `threshold` blocks, so at least one block is equal.
fn near_pairs_indexed(
    hashed: &[(usize, u64)],
    threshold: u32,
    cancel: &AtomicBool,
    mut visit: impl FnMut(usize, usize),
) -> u64 {
    let blocks = (threshold + 1).min(64);
    let block = |hash: u64, b: u32| {
        let start = b * 64 / blocks;
        let width = (b + 1) * 64 / blocks - start;
        (hash >> start) & (u64::MAX >> (64 - width))
    };
    let mut index: Vec<HashMap<u64, Vec<usize>>> = (0..blocks).map(|_| HashMap::new()).collect();
    // The last query that saw each entry, to compare each candidate one time.
    let mut seen = vec![usize::MAX; hashed.len()];
    let mut compared = 0;
    for (n, &(i, hi)) in hashed.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        for (b, table) in index.iter_mut().enumerate() {
            let bucket = table.entry(block(hi, b as u32)).or_default();
            for &m in bucket.iter() {
                if seen[m] == n {
                    continue;
                }
                seen[m] = n;
                compared += 1;
                let (j, hj) = hashed[m];
                if crate::phash::hamming(hi, hj) <= threshold {
                    visit(j, i);
                }
            }
            bucket.push(n);
        }
    }
    compared
}

/// Find duplicate groups among `photos`.
///
/// `threshold` is the maximum Hamming distance (0..=64) between two dHashes for
/// a near-duplicate match. A threshold of `0` matches only identical dHashes
/// (in practice, exact or visually identical). Photos with a `0` perceptual
/// hash (not computable) match only by exact SHA-256.
///
/// The scan stops early and returns what it has if `cancel` is set.
///
/// `banned` holds photo-id pairs the user marked "not a duplicate". A banned
/// pair is never unioned directly, so two photos the user separated do not group
/// together on their own. A third photo that matches both can still bridge them
/// (union-find is transitive); that case is rare and acceptable for now.
pub fn find_duplicates(
    photos: &[Photo],
    threshold: u32,
    banned: &HashSet<(i64, i64)>,
    cancel: &AtomicBool,
) -> Vec<DupGroup> {
    let n = photos.len();
    let mut uf = UnionFind::new(n);

    // Exact pass: union photos that share a non-empty SHA-256 hash.
    {
        let mut by_hash: HashMap<&str, usize> = HashMap::new();
        for (i, p) in photos.iter().enumerate() {
            if p.hash.is_empty() {
                continue;
            }
            match by_hash.get(p.hash.as_str()) {
                Some(&j) => {
                    if !banned.contains(&norm_pair(photos[i].id, photos[j].id)) {
                        uf.union(i, j);
                    }
                }
                None => {
                    by_hash.insert(p.hash.as_str(), i);
                }
            }
        }
    }

    // Near pass: compare the perceptual hashes.
    if threshold > 0 {
        let hashed: Vec<(usize, u64)> = photos
            .iter()
            .enumerate()
            .filter(|(_, p)| p.phash != 0)
            .map(|(i, p)| (i, p.phash))
            .collect();
        let visit = |i: usize, j: usize| {
            if !banned.contains(&norm_pair(photos[i].id, photos[j].id)) {
                uf.union(i, j);
            }
        };
        if hashed.len() >= INDEX_MIN_PHOTOS && threshold <= INDEX_MAX_THRESHOLD {
            near_pairs_indexed(&hashed, threshold, cancel, visit);
        } else {
            near_pairs_all(&hashed, threshold, cancel, visit);
        }
    }

    // Collect connected components with more than one member.
    let mut groups: HashMap<usize, Vec<Photo>> = HashMap::new();
    for i in 0..n {
        let root = uf.find(i);
        groups.entry(root).or_default().push(photos[i].clone());
    }

    let mut out: Vec<DupGroup> = groups
        .into_values()
        .filter(|g| g.len() > 1)
        .map(|g| {
            let keep_id = choose_keep(&g);
            DupGroup {
                photos: g,
                keep_id,
            }
        })
        .collect();

    // Stable output: order groups by their keep photo id, and photos within a
    // group with the keep first, then by id.
    for g in out.iter_mut() {
        let keep = g.keep_id;
        g.photos.sort_by(|a, b| {
            (b.id == keep)
                .cmp(&(a.id == keep))
                .then(a.id.cmp(&b.id))
        });
    }
    out.sort_by_key(|g| g.keep_id);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(id: i64, hash: &str, phash: u64, w: i32, h: i32, name: &str) -> Photo {
        Photo {
            id,
            hash: hash.to_string(),
            phash,
            width: w,
            height: h,
            filename: name.to_string(),
            ..Default::default()
        }
    }

    /// A library with one folder that holds `files`, not indexed yet.
    fn unindexed(files: &[(&str, &[u8])]) -> (tempfile_dir::Dir, Library, Vec<Photo>) {
        let dir = tempfile_dir::Dir::new();
        let lib = Library::open_at(dir.0.join("library.db")).unwrap();
        let fid = lib
            .upsert_folder(&crate::model::Folder {
                path: dir.0.to_string_lossy().into_owned(),
                name: "f".into(),
                ..Default::default()
            })
            .unwrap();
        for (name, bytes) in files {
            let path = dir.0.join(name);
            if !bytes.is_empty() {
                std::fs::write(&path, bytes).unwrap();
            }
            lib.upsert_photo_structure(&Photo {
                folder_id: fid,
                path: path.to_string_lossy().into_owned(),
                filename: name.to_string(),
                ..Default::default()
            })
            .unwrap();
        }
        let photos = lib.photos_in_folders(&[fid]).unwrap();
        (dir, lib, photos)
    }

    #[test]
    fn exact_search_hashes_bytes_without_decoding() {
        // "missing.jpg" has no file on disk, so it is unreadable.
        let (_dir, lib, mut photos) = unindexed(&[
            ("a.jpg", b"same"),
            ("b.jpg", b"same"),
            ("c.jpg", b"other"),
            ("missing.jpg", b""),
        ]);
        let cancel = AtomicBool::new(false);
        let mut decodes = 0;
        let report = fill_hashes_with(
            &lib,
            &mut photos,
            0,
            &cancel,
            |_, _| {},
            crate::scan::hash_file,
            |_, _| {
                decodes += 1;
                Ok(1)
            },
        );
        assert_eq!(report.unreadable, 1);
        assert_eq!(decodes, 0);
        let g = find_duplicates(&photos, 0, &HashSet::new(), &cancel);
        assert_eq!(g.len(), 1);
        let names: Vec<&str> = g[0].photos.iter().map(|p| p.filename.as_str()).collect();
        assert_eq!(names, ["a.jpg", "b.jpg"]);

        // The stored hashes need no more file reads.
        let fid = photos[0].folder_id;
        let mut cached = lib.photos_in_folders(&[fid]).unwrap();
        cached.retain(|p| p.filename != "missing.jpg");
        let mut reads = 0;
        fill_hashes_with(
            &lib,
            &mut cached,
            0,
            &cancel,
            |_, _| {},
            |p| {
                reads += 1;
                crate::scan::hash_file(p)
            },
            |_, _| Ok(0),
        );
        assert_eq!(reads, 0);
        assert_eq!(find_duplicates(&cached, 0, &HashSet::new(), &cancel).len(), 1);
    }

    #[test]
    fn cancel_stops_hashing() {
        let (_dir, lib, mut photos) = unindexed(&[("a.jpg", b"same"), ("b.jpg", b"same")]);
        fill_hashes(&lib, &mut photos, 0, &AtomicBool::new(true), |_, _| {});
        assert!(photos.iter().all(|p| p.hash.is_empty()));
    }

    /// Simulate indexing of a changed file: new metadata and new hashes.
    fn reindex(lib: &Library, p: &Photo, size: i64) {
        lib.upsert_photo_structure(&Photo {
            size,
            mod_time: p.mod_time + 1,
            ..p.clone()
        })
        .unwrap();
        lib.enrich_photo(p.id, 0, 1, 1, "newer", 99).unwrap();
    }

    #[test]
    fn delayed_batch_keeps_newer_hashes() {
        let (_dir, lib, mut photos) = unindexed(&[("a.jpg", b"same"), ("b.jpg", b"same")]);
        let first = photos[0].clone();
        let fid = first.folder_id;
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        fill_hashes_with(
            &lib,
            &mut photos,
            6,
            &cancel,
            |_, _| {},
            crate::scan::hash_file,
            |_, _| {
                calls += 1;
                // The hashes of the first photo wait in the batches.
                if calls == 2 {
                    reindex(&lib, &first, first.size + 1);
                }
                Ok(5)
            },
        );
        let stored = lib.photos_in_folders(&[fid]).unwrap();
        assert_eq!((stored[0].hash.as_str(), stored[0].phash), ("newer", 99));
        assert_eq!(stored[1].phash, 5);
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].filename, "b.jpg");
    }

    #[test]
    fn delayed_batch_reuses_hashes_of_the_same_version() {
        let (_dir, lib, mut photos) = unindexed(&[("a.jpg", b"same"), ("b.jpg", b"same")]);
        let id = photos[0].id;
        let mut calls = 0;
        fill_hashes_with(
            &lib,
            &mut photos,
            6,
            &AtomicBool::new(false),
            |_, _| {},
            crate::scan::hash_file,
            |_, _| {
                calls += 1;
                if calls == 2 {
                    lib.enrich_photo(id, 0, 1, 1, "indexed", 99).unwrap();
                }
                Ok(5)
            },
        );
        assert_eq!(photos.len(), 2);
        assert_eq!((photos[0].hash.as_str(), photos[0].phash), ("indexed", 99));
    }

    /// Fail the save of the batch that contains photo `n`, then search again.
    fn save_failure(n: usize) {
        let names: Vec<String> = (0..HASH_BATCH + 1).map(|i| format!("{i:04}.jpg")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|s| (s.as_str(), &b"x"[..])).collect();
        let (dir, lib, mut photos) = unindexed(&files);
        let fid = photos[0].folder_id;
        let db = rusqlite::Connection::open(dir.0.join("library.db")).unwrap();
        db.execute_batch(&format!(
            "CREATE TRIGGER fail BEFORE UPDATE OF hash ON photos WHEN old.id = {}
             BEGIN SELECT RAISE(ABORT, 'test'); END",
            photos[n].id
        ))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let report = fill_hashes(&lib, &mut photos, 0, &cancel, |_, _| {});
        assert!(report.save_failed);
        assert_eq!(report.note(), " Some hashes could not be saved.");
        assert_eq!(photos.len(), HASH_BATCH + 1);
        assert!(photos.iter().all(|p| !p.hash.is_empty()));

        let mut again = lib.photos_in_folders(&[fid]).unwrap();
        let missing = again.iter().filter(|p| p.hash.is_empty()).count();
        assert_eq!(missing, if n < HASH_BATCH { HASH_BATCH } else { 1 });
        db.execute_batch("DROP TRIGGER fail").unwrap();
        let report = fill_hashes(&lib, &mut again, 0, &cancel, |_, _| {});
        assert_eq!(report, HashReport::default());
        let stored = lib.photos_in_folders(&[fid]).unwrap();
        assert!(stored.iter().all(|p| !p.hash.is_empty()));
    }

    #[test]
    fn failed_full_batch_is_reported_and_retried() {
        save_failure(0);
    }

    #[test]
    fn failed_last_batch_is_reported_and_retried() {
        save_failure(HASH_BATCH);
    }

    #[test]
    fn similarity_search_reports_decode_failures() {
        let dir = tempfile_dir::Dir::new();
        let uniform = dir.0.join("uniform.png");
        image::RgbImage::from_pixel(16, 16, image::Rgb([90, 90, 90]))
            .save(&uniform)
            .unwrap();
        let uniform = std::fs::read(uniform).unwrap();
        let files: [(&str, &[u8]); 2] = [
            ("damaged.jpg", b"\xff\xd8\xff damaged"),
            ("flat.png", &uniform),
        ];
        let (_dir, lib, mut photos) = unindexed(&files);
        let cancel = AtomicBool::new(false);

        let mut exact = photos.clone();
        let mut decodes = 0;
        fill_hashes_with(
            &lib,
            &mut exact,
            0,
            &cancel,
            |_, _| {},
            crate::scan::hash_file,
            |_, _| {
                decodes += 1;
                Ok(0)
            },
        );
        assert_eq!(decodes, 0);

        let report = fill_hashes(&lib, &mut photos, 6, &cancel, |_, _| {});
        assert_eq!(
            report,
            HashReport {
                undecodable: 1,
                ..Default::default()
            }
        );
    }

    mod tempfile_dir {
        pub struct Dir(pub std::path::PathBuf);

        impl Dir {
            pub fn new() -> Dir {
                static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let p = std::env::temp_dir()
                    .join(format!("pichouse-dedup-{}-{n}", std::process::id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Dir(p)
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    /// Pseudo-random hashes (splitmix64). Each group of four is a base hash and
    /// copies at a distance of 1 to 18 bits from it.
    fn clustered_hashes(n: usize) -> Vec<(usize, u64)> {
        let mut state = 7u64;
        let mut next = move || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        let mut base = 0;
        (0..n)
            .map(|i| {
                if i % 4 == 0 {
                    base = next();
                    return (i, base);
                }
                let mut h = base;
                let flips = 1 + next() % 18;
                while u64::from((h ^ base).count_ones()) < flips {
                    h ^= 1 << (next() % 64);
                }
                (i, h)
            })
            .collect()
    }

    type PairFn = fn(&[(usize, u64)], u32, &AtomicBool, &mut dyn FnMut(usize, usize)) -> u64;

    fn pairs(
        f: PairFn,
        hashed: &[(usize, u64)],
        threshold: u32,
    ) -> (Vec<(usize, usize)>, u64) {
        let mut out = Vec::new();
        let compared = f(hashed, threshold, &AtomicBool::new(false), &mut |i, j| out.push((i, j)));
        out.sort_unstable();
        (out, compared)
    }

    fn all(h: &[(usize, u64)], t: u32, c: &AtomicBool, v: &mut dyn FnMut(usize, usize)) -> u64 {
        near_pairs_all(h, t, c, v)
    }

    fn indexed(h: &[(usize, u64)], t: u32, c: &AtomicBool, v: &mut dyn FnMut(usize, usize)) -> u64 {
        near_pairs_indexed(h, t, c, v)
    }

    #[test]
    fn index_finds_the_same_pairs() {
        let hashed = clustered_hashes(600);
        for t in 1..=16 {
            let (want, _) = pairs(all, &hashed, t);
            let (got, _) = pairs(indexed, &hashed, t);
            assert!(!want.is_empty());
            assert_eq!(got, want, "threshold {t}");
        }
    }

    #[test]
    fn large_set_groups_match_full_compare() {
        let photos: Vec<Photo> = clustered_hashes(INDEX_MIN_PHOTOS + 400)
            .into_iter()
            .map(|(i, h)| photo(i as i64 + 1, "", h, 100, 100, "a.jpg"))
            .collect();
        let hashed: Vec<(usize, u64)> = photos.iter().map(|p| p.phash).enumerate().collect();
        for t in [1, 6, INDEX_MAX_THRESHOLD] {
            let (want, _) = pairs(all, &hashed, t);
            // Ban some matching pairs.
            let banned: HashSet<(i64, i64)> = want
                .iter()
                .step_by(3)
                .map(|&(i, j)| norm_pair(photos[i].id, photos[j].id))
                .collect();
            let mut uf = UnionFind::new(photos.len());
            for &(i, j) in &want {
                if !banned.contains(&norm_pair(photos[i].id, photos[j].id)) {
                    uf.union(i, j);
                }
            }
            let mut expect: HashMap<usize, Vec<i64>> = HashMap::new();
            for (i, p) in photos.iter().enumerate() {
                expect.entry(uf.find(i)).or_default().push(p.id);
            }
            let mut expect: Vec<Vec<i64>> = expect.into_values().filter(|g| g.len() > 1).collect();
            expect.sort();
            let mut got: Vec<Vec<i64>> =
                find_duplicates(&photos, t, &banned, &AtomicBool::new(false))
                    .iter()
                    .map(|g| {
                        let mut ids: Vec<i64> = g.photos.iter().map(|p| p.id).collect();
                        ids.sort_unstable();
                        ids
                    })
                    .collect();
            got.sort();
            assert_eq!(got, expect, "threshold {t}");
        }
    }

    /// cargo test --release bench_near -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_near() {
        for n in [2_000, 10_000, 50_000] {
            let hashed = clustered_hashes(n);
            for t in [1, 6, 8, 10, 11, 12] {
                for (name, f) in [("all", all as PairFn), ("index", indexed)] {
                    let start = std::time::Instant::now();
                    let (found, compared) = pairs(f, &hashed, t);
                    println!(
                        "n={n} t={t} {name}: {compared} compared, {} pairs, {:?}",
                        found.len(),
                        start.elapsed()
                    );
                }
            }
        }
    }

    #[test]
    fn exact_hash_groups() {
        let ps = vec![
            photo(1, "aa", 0, 100, 100, "a.jpg"),
            photo(2, "aa", 0, 100, 100, "b.jpg"),
            photo(3, "bb", 0, 100, 100, "c.jpg"),
        ];
        let g = find_duplicates(&ps, 0, &HashSet::new(), &AtomicBool::new(false));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].photos.len(), 2);
    }

    #[test]
    fn near_phash_groups_within_threshold() {
        let ps = vec![
            photo(1, "", 0b1111, 100, 100, "a.jpg"),
            photo(2, "", 0b1110, 100, 100, "b.jpg"),
        ];
        assert_eq!(find_duplicates(&ps, 1, &HashSet::new(), &AtomicBool::new(false)).len(), 1);
        assert_eq!(find_duplicates(&ps, 0, &HashSet::new(), &AtomicBool::new(false)).len(), 0);
    }

    #[test]
    fn keep_prefers_larger_then_lossless() {
        let ps = vec![
            photo(1, "aa", 0, 100, 100, "small.jpg"),
            photo(2, "aa", 0, 200, 200, "big.jpg"),
        ];
        let g = find_duplicates(&ps, 0, &HashSet::new(), &AtomicBool::new(false));
        assert_eq!(g[0].keep_id, 2);

        let ps = vec![
            photo(1, "aa", 0, 100, 100, "x.jpg"),
            photo(2, "aa", 0, 100, 100, "x.png"),
        ];
        let g = find_duplicates(&ps, 0, &HashSet::new(), &AtomicBool::new(false));
        assert_eq!(g[0].keep_id, 2);
    }

    #[test]
    fn banned_pair_is_not_grouped() {
        let ps = vec![
            photo(1, "aa", 0, 100, 100, "a.jpg"),
            photo(2, "aa", 0, 100, 100, "b.jpg"),
        ];
        let mut banned = HashSet::new();
        banned.insert(norm_pair(2, 1)); // order independent
        let g = find_duplicates(&ps, 0, &banned, &AtomicBool::new(false));
        assert_eq!(g.len(), 0);
    }
}
