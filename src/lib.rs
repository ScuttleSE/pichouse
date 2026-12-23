//! pichouse core library: database, scanning, thumbnails, and the AI, face,
//! Immich, and PTR back ends. The UI binaries use this library.

pub mod ai;
pub mod db;
pub mod dedup;
pub mod edit;
pub mod face;
pub mod immich;
pub mod model;
pub mod media_check;
pub mod phash;
pub mod ptr;
pub mod reconcile;
pub mod scan;
pub mod stashapp_db;
pub mod stashbox;
pub mod styleface;
pub mod thumb;
pub mod version;
pub mod prefs;
