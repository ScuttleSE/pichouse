//! Identify videos directly against the live stashdb.org API, for videos
//! Stash's own local database never matched. See issue #41 on the "Stash
//! metadata backfill" Gitea milestone.

use crate::db::{FingerprintScope, Library, LookupMode, LookupResult};
use crate::model::Photo;
use crate::stashapp_db::StashScene;

use super::client::{Client, ScrapedScene, BATCH_SIZE};

/// A tie-break phash match counts only within this Hamming distance, the
/// same threshold stash-app's own duplicate detector uses
/// (`pkg/utils/phash.go::FindDuplicates`), and the same one
/// `src/db/stashdb.rs`'s local tie-break uses.
const HAMMING_THRESHOLD: u32 = 8;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackfillStats {
    pub matched: usize,
    pub unmatched: usize,
    /// The video's phash could not be computed (for example, ffmpeg
    /// failed or the file vanished), so it was not sent to the API.
    pub hash_errors: usize,
}

/// Which of [`run`]'s two passes a progress report belongs to, so the
/// caller can show a different status-bar message for each
/// (`"Hashing {done}/{total}"`, then `"Matching {done}/{total}"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackfillPhase {
    Hashing,
    Matching,
}

/// Identify selected videos with no Stash match yet
/// ([`Library::stash_lookup_queue`]) against the live stashdb.org
/// API, using the stash-box-compatible phash
/// (`pichouse_playback::stashphash::video_phash`, cached in
/// `video_metadata.stash_phash` as it is computed, so a re-run does not
/// redo the ffmpeg work).
///
/// `on_progress(phase, done, total)` is called once per video within each
/// phase, so the caller can show a running count.
pub fn run(
    lib: &Library,
    client: &Client,
    scopes: &[FingerprintScope],
    mode: LookupMode,
    cancelled: &dyn Fn() -> bool,
    mut on_progress: impl FnMut(BackfillPhase, usize, usize),
) -> std::result::Result<BackfillStats, String> {
    let videos = lib.stash_lookup_queue(scopes, mode, cancelled).map_err(|e| e.to_string())?;
    let total = videos.len();
    let mut stats = BackfillStats::default();

    let mut hashed: Vec<(Photo, u64)> = Vec::new();
    for (i, photo) in videos.iter().enumerate() {
        if cancelled() { return Err("Identification cancelled".into()); }
        match phash_for(lib, photo, cancelled) {
            Some(h) => hashed.push((photo.clone(), h)),
            None => stats.hash_errors += 1,
        }
        on_progress(BackfillPhase::Hashing, i + 1, total);
    }

    let matching_total = hashed.len();
    let mut done = 0usize;
    for chunk in hashed.chunks(BATCH_SIZE) {
        let hashes: Vec<u64> = chunk.iter().map(|(_, h)| *h).collect();
        let results = match client.find_cancellable(&hashes, cancelled) {
            Ok(results) => results,
            Err(super::client::Error::Cancelled) => return Err("Identification cancelled".into()),
            Err(e) => {
                for (photo, hash) in chunk {
                    lib.record_stash_lookup(photo, *hash, LookupResult::ApiError).map_err(|e| e.to_string())?;
                }
                return Err(e.to_string());
            }
        };
        // Save the complete response. Cancellation stops the next batch.
        for ((photo, hash), candidates) in chunk.iter().zip(results) {
            match best_match(*hash, &candidates) {
                Some((scene, distance)) => {
                    if lib.record_stash_lookup(photo, *hash, LookupResult::Matched(&scene, distance))
                        .map_err(|e| e.to_string())? {
                        stats.matched += 1;
                    }
                }
                None => {
                    if lib.record_stash_lookup(photo, *hash, LookupResult::NoMatch).map_err(|e| e.to_string())? {
                        stats.unmatched += 1;
                    }
                }
            }
            done += 1;
            on_progress(BackfillPhase::Matching, done, matching_total);
        }
    }
    Ok(stats)
}

/// Compute (and cache) one video's stash-box phash. Logs and returns
/// `None` on failure, rather than failing the whole run.
fn phash_for(lib: &Library, photo: &Photo, cancelled: &dyn Fn() -> bool) -> Option<u64> {
    if let Ok(Some(h)) = lib.cached_stash_phash(photo.id) {
        return Some(h);
    }
    let duration_ms = lib
        .video_durations(std::iter::once(photo))
        .ok()?
        .get(&photo.id)
        .copied()
        .unwrap_or(0);
    match pichouse_playback::stashphash::video_phash_cancellable(std::path::Path::new(&photo.path), duration_ms, cancelled) {
        Ok(h) => lib.save_stash_fingerprint(photo, h).ok()?.then_some(h),
        Err(_) if cancelled() => None,
        Err(e) => {
            log::warn!("stash phash for {}: {e:#}", photo.path);
            None
        }
    }
}

/// The candidate with the lowest Hamming distance to `hash`, if that
/// distance is at most [`HAMMING_THRESHOLD`].
fn best_match(hash: u64, candidates: &[ScrapedScene]) -> Option<(StashScene, u32)> {
    candidates
        .iter()
        .flat_map(|c| {
            c.phashes.iter().map(move |&p| (c, pichouse_playback::stashphash::hamming(hash, p)))
        })
        .min_by_key(|(_, distance)| *distance)
        .filter(|(_, distance)| *distance <= HAMMING_THRESHOLD)
        .map(|(c, distance)| (to_stash_scene(c), distance))
}

/// Adapt a `ScrapedScene` (from the live API) to the `StashScene` shape
/// [`Library::insert_stash_match`] already knows how to store. The fields
/// it does not read (`basename`, `size`, `duration_ms`, `phash`) are left
/// at their defaults.
fn to_stash_scene(c: &ScrapedScene) -> StashScene {
    StashScene {
        stash_id: c.id.clone(),
        title: c.title.clone(),
        date: c.release_date.clone(),
        studio: c.studio.clone(),
        tags: c.tags.clone(),
        performers: c.performers.clone(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scraped(id: &str, phashes: Vec<u64>) -> ScrapedScene {
        ScrapedScene { id: id.into(), phashes, ..Default::default() }
    }

    #[test]
    fn accepts_eight_different_bits_and_rejects_nine() {
        assert_eq!(best_match(0, &[scraped("eight", vec![0xff])]).unwrap().1, 8);
        assert!(best_match(0, &[scraped("nine", vec![0x1ff])]).is_none());
    }

    #[test]
    fn picks_the_closest_candidate_within_the_threshold() {
        let candidates = vec![scraped("far", vec![u64::MAX]), scraped("close", vec![0b1])];
        let (scene, distance) = best_match(0, &candidates).unwrap();
        assert_eq!(scene.stash_id, "close");
        assert_eq!(distance, 1);
    }

    #[test]
    fn no_candidate_within_the_threshold_is_none() {
        let candidates = vec![scraped("far", vec![u64::MAX])];
        assert!(best_match(0, &candidates).is_none());
    }

    #[test]
    fn empty_candidates_is_none() {
        assert!(best_match(0, &[]).is_none());
    }
}
