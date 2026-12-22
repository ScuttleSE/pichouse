//! The "New folders" tree logic.

#[path = "nftree.rs"]
#[allow(dead_code)]
mod nftree_impl;

pub use nftree_impl::{build, NfNode, NFDIR_PREFIX, NFPARENT_PREFIX};
