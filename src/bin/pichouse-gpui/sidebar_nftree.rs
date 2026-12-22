//! The "New folders" tree logic. It is shared with the GTK UI.

#[path = "../../ui/nftree.rs"]
#[allow(dead_code)]
mod nftree_impl;

pub use nftree_impl::{build, NfNode, NFDIR_PREFIX, NFPARENT_PREFIX};
