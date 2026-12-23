//! Live identification against the stashdb.org stash-box GraphQL API, for
//! videos Stash's own local database never matched. See issues #41 (this
//! module) and #42/#43 on the "Stash metadata backfill" Gitea milestone.

pub mod backfill;
pub mod client;

/// StashDB reports whole seconds. Pichouse stores milliseconds.
pub fn durations_match(local_ms: i64, fingerprint_ms: i64, scene_ms: Option<i64>) -> bool {
    let close = |ms: i64| ms > 0 && local_ms.abs_diff(ms) <= 2_000;
    local_ms > 0 && close(fingerprint_ms) && scene_ms.is_none_or(close)
}
