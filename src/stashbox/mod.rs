//! Live identification against the stashdb.org stash-box GraphQL API, for
//! videos Stash's own local database never matched. See issues #41 (this
//! module) and #42/#43 on the "Stash metadata backfill" Gitea milestone.

pub mod backfill;
pub mod client;
