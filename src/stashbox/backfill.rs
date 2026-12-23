//! Identify videos directly against the live stashdb.org API, for videos
//! Stash's own local database never matched. See issue #41 on the "Stash
//! metadata backfill" Gitea milestone.

use crate::db::{FingerprintScope, Library, LookupMode, LookupResult, StashCandidate};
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
    pub missing_duration: usize,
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
    let videos = lib.lookup_queue_for(client.provider, scopes, mode, cancelled).map_err(|e| e.to_string())?;
    let total = videos.len();
    let mut stats = BackfillStats::default();

    let mut hashed: Vec<(Photo, u64, i64)> = Vec::new();
    for (i, (photo, duration_ms)) in videos.into_iter().enumerate() {
        if cancelled() { return Err("Identification cancelled".into()); }
        if duration_ms <= 0 {
            stats.missing_duration += 1;
        } else {
            match phash_for(lib, &photo, duration_ms, cancelled) {
                Some(h) => hashed.push((photo, h, duration_ms)),
                None => stats.hash_errors += 1,
            }
        }
        on_progress(BackfillPhase::Hashing, i + 1, total);
    }

    let matching_total = hashed.len();
    let mut done = 0usize;
    for chunk in hashed.chunks(BATCH_SIZE) {
        let hashes: Vec<u64> = chunk.iter().map(|(_, h, _)| *h).collect();
        let results = match client.find_cancellable(&hashes, cancelled) {
            Ok(results) => results,
            Err(super::client::Error::Cancelled) => return Err("Identification cancelled".into()),
            Err(e) => {
                for (photo, hash, _) in chunk {
                    lib.record_lookup_for(client.provider, photo, *hash, LookupResult::ApiError).map_err(|e| e.to_string())?;
                }
                return Err(e.to_string());
            }
        };
        // Save the complete response. Cancellation stops the next batch.
        for ((photo, hash, duration_ms), candidates) in chunk.iter().zip(results) {
            let choices = best_candidates(*hash, *duration_ms, &candidates);
            let result = if choices.is_empty() { LookupResult::NoMatch } else { LookupResult::Candidates(&choices) };
            if lib.record_lookup_for(client.provider, photo, *hash, result).map_err(|e| e.to_string())? {
                if choices.is_empty() { stats.unmatched += 1; } else { stats.matched += 1; }
            }
            done += 1;
            on_progress(BackfillPhase::Matching, done, matching_total);
        }
    }
    Ok(stats)
}

/// Compute (and cache) one video's stash-box phash. Logs and returns
/// `None` on failure, rather than failing the whole run.
fn phash_for(lib: &Library, photo: &Photo, duration_ms: i64, cancelled: &dyn Fn() -> bool) -> Option<u64> {
    if let Ok(Some(h)) = lib.cached_stash_phash(photo.id) {
        return Some(h);
    }
    match pichouse_playback::stashphash::video_phash_cancellable(std::path::Path::new(&photo.path), duration_ms, cancelled) {
        Ok(h) => lib.save_stash_fingerprint(photo, h).ok()?.then_some(h),
        Err(_) if cancelled() => None,
        Err(e) => {
            log::warn!("stash phash for {}: {e:#}", photo.path);
            None
        }
    }
}

/// Check the duration and distance of the same fingerprint, even for an exact hash.
pub fn matching_fingerprint(hash: u64, local_ms: i64, scene: &ScrapedScene) -> Option<(u32, i64)> {
    scene.phashes.iter()
        .filter(|p| super::durations_match(local_ms, p.duration_ms, scene.duration_ms))
        .map(|p| (pichouse_playback::stashphash::hamming(hash, p.hash), p.duration_ms))
        .filter(|(distance, _)| *distance <= HAMMING_THRESHOLD)
        .min_by_key(|(distance, ms)| (*distance, local_ms.abs_diff(*ms)))
}

/// Keep one entry per scene at the lowest valid distance. API order can change.
pub fn best_candidates(hash: u64, local_ms: i64, candidates: &[ScrapedScene]) -> Vec<StashCandidate> {
    let mut valid: Vec<_> = candidates.iter().filter_map(|scene| {
        let (distance, ms) = matching_fingerprint(hash, local_ms, scene)?;
        Some((scene, distance, ms))
    }).collect();
    let Some(lowest) = valid.iter().map(|(_, d, _)| *d).min() else { return Vec::new() };
    valid.retain(|(_, d, _)| *d == lowest);
    valid.sort_by(|a, b| a.0.id.cmp(&b.0.id).then_with(|| local_ms.abs_diff(a.2).cmp(&local_ms.abs_diff(b.2))));
    valid.dedup_by(|a, b| a.0.id == b.0.id);
    valid.into_iter().map(|(scene, distance, ms)| StashCandidate {
        scene: to_stash_scene(scene, ms), distance, scene_ms: scene.duration_ms,
    }).collect()
}

/// Keep the duration of the selected fingerprint separate from the scene duration.
fn to_stash_scene(c: &ScrapedScene, fingerprint_ms: i64) -> StashScene {
    StashScene {
        duration_ms: fingerprint_ms,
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
        let phashes = phashes.into_iter().map(|hash| crate::stashbox::client::SceneFingerprint {
            hash, duration_ms: 120_000,
        }).collect();
        ScrapedScene { id: id.into(), phashes, ..Default::default() }
    }

    #[test]
    fn exact_hash_still_requires_the_correct_file_and_scene_durations() {
        let mut scene = scraped("candidate", vec![42, u64::MAX]);
        scene.phashes[0].duration_ms = 2_301_000;
        scene.phashes[1].duration_ms = 1_573_000;
        assert_eq!(matching_fingerprint(42, 1_573_890, &scene), None);
        scene.phashes[0].duration_ms = 1_573_000;
        scene.duration_ms = Some(2_301_000);
        assert_eq!(matching_fingerprint(42, 1_573_890, &scene), None);
        scene.duration_ms = Some(1_574_000);
        assert_eq!(matching_fingerprint(42, 1_573_890, &scene), Some((0, 1_573_000)));
    }

    #[test]
    fn three_exact_hits_keep_only_the_two_with_valid_durations() {
        let candidates = [2301, 1573, 1573].into_iter().enumerate().map(|(i, seconds)| {
            let mut scene = scraped(&i.to_string(), vec![42]);
            scene.phashes[0].duration_ms = 1_573_000;
            scene.duration_ms = Some(seconds * 1000);
            scene
        }).collect::<Vec<_>>();
        let choices = best_candidates(42, 1_573_890, &candidates);
        assert_eq!(choices.iter().map(|c| c.scene.stash_id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
        assert_eq!(best_candidates(42, 1_573_890, &candidates[..2])[0].scene.stash_id, "1");
    }

    #[test]
    fn duration_boundary_and_ambiguous_scenes() {
        let candidates = [scraped("a", vec![1]), scraped("b", vec![1])];
        assert_eq!(best_candidates(1, 120_000, &candidates).len(), 2);
        let scene = &candidates[0];
        assert!(matching_fingerprint(1, 0, scene).is_none());
        assert!(matching_fingerprint(1, 122_000, scene).is_some());
        assert!(matching_fingerprint(1, 117_999, scene).is_none());
        assert!(matching_fingerprint(1, 122_001, scene).is_none());
    }

    #[test]
    fn accepts_eight_different_bits_and_rejects_nine() {
        assert_eq!(best_candidates(0, 120_000, &[scraped("eight", vec![0xff])])[0].distance, 8);
        assert!(best_candidates(0, 120_000, &[scraped("nine", vec![0x1ff])]).is_empty());
    }

    #[test]
    fn picks_the_closest_candidate_within_the_threshold() {
        let candidates = vec![scraped("far", vec![3]), scraped("close", vec![1, 2]), scraped("close", vec![1])];
        let choices = best_candidates(0, 120_000, &candidates);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].scene.stash_id, "close");
        assert_eq!(choices[0].distance, 1);
    }

    #[test]
    fn no_candidate_within_the_threshold_is_none() {
        let candidates = vec![scraped("far", vec![u64::MAX])];
        assert!(best_candidates(0, 120_000, &candidates).is_empty());
    }

    #[test]
    fn empty_candidates_is_none() {
        assert!(best_candidates(0, 120_000, &[]).is_empty());
    }
}
