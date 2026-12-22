//! Thumbnails and previews of Immich assets. A photo from Immich has the
//! pseudo path `immich://<server_id>/<asset_id>` and a negative photo id.

use pichouse::db::{ImmichThumbs, Library};

use crate::immich::parse_immich_path as parse;

fn client(lib: &Library, server_id: i64) -> Option<pichouse::immich::Client> {
    let s = lib.immich_server(server_id).ok()??;
    Some(pichouse::immich::Client::new(&s.base_url, &s.api_key))
}

/// The thumbnail bytes of an asset. The disk cache comes first. A download
/// goes into the cache.
pub fn thumbnail(lib: &Library, path: &str) -> Option<Vec<u8>> {
    let (sid, asset) = parse(path)?;
    let cache = ImmichThumbs::open_for_server(sid).ok();
    if let Some(c) = &cache {
        if let Ok(Some(b)) = c.get(&asset) {
            if !b.is_empty() {
                return Some(b);
            }
        }
    }
    let b = client(lib, sid)?.asset_thumbnail(&asset).ok().filter(|b| !b.is_empty())?;
    if let Some(c) = &cache {
        let _ = c.put(&asset, &b);
    }
    Some(b)
}

/// The large preview bytes of an asset, for the viewer.
pub fn preview(lib: &Library, path: &str) -> Option<Vec<u8>> {
    let (sid, asset) = parse(path)?;
    client(lib, sid)?.asset_preview(&asset).ok()
}
