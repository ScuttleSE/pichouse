//! Album tree helpers for the sidebar: filing a dropped "New folders" subtree
//! into an album, and the drag payload of a sidebar row.

use std::collections::HashMap;

use gpui_kit::*;
use pichouse::db::Library;

/// What a sidebar row drags.
#[derive(Clone, Debug, PartialEq)]
pub enum DragKey {
    Folder(i64),
    NfDir(String),
    NfParent(String),
    Album(i64),
    VAlbum(i64),
    /// A person (false) or a character (true).
    Owner(bool, i64),
    /// A person group (false) or a character group (true).
    FaceGroup(bool, i64),
}

/// The drag payload of a sidebar row.
#[derive(Clone)]
pub struct DraggedNode {
    pub keys: std::rc::Rc<Vec<DragKey>>,
    pub label: String,
}

impl Render for DraggedNode {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x2f4f7f))
            .text_color(rgb(0xffffff))
            .text_sm()
            .child(self.label.clone())
    }
}

struct Mapper {
    album_by_key: HashMap<(i64, String), i64>,
}

impl Mapper {
    fn new(lib: &Library) -> Mapper {
        let mut album_by_key = HashMap::new();
        for a in lib.albums().unwrap_or_default() {
            album_by_key.insert((a.parent_id, a.name.clone()), a.id);
        }
        Mapper { album_by_key }
    }

    fn ensure_album(&mut self, lib: &Library, parent_id: i64, name: &str) -> Option<i64> {
        let key = (parent_id, name.to_string());
        if let Some(&id) = self.album_by_key.get(&key) {
            return Some(id);
        }
        let id = lib.create_album(name, parent_id).ok()?;
        self.album_by_key.insert(key, id);
        Some(id)
    }
}

/// File a dropped "New folders" subtree into `target_album`. The on-disk
/// nesting below `base` is kept. Same logic as `ui::albumtree`.
pub fn file_subtree_under_album(lib: &Library, base: &str, folders: &[(i64, String)], target_album: i64) {
    let base = base.trim_end_matches(std::path::MAIN_SEPARATOR);
    let base_name = std::path::Path::new(base)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| base.to_string());
    let mut mapper = Mapper::new(lib);
    let Some(base_album) = mapper.ensure_album(lib, target_album, &base_name) else {
        return;
    };
    for (fid, path) in folders {
        let p = path.trim_end_matches(std::path::MAIN_SEPARATOR);
        let Ok(rel) = std::path::Path::new(p).strip_prefix(base) else {
            continue;
        };
        let comps: Vec<String> = rel
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        let mut parent = base_album;
        let mut ok = true;
        for name in comps.iter().take(comps.len().saturating_sub(1)) {
            match mapper.ensure_album(lib, parent, name) {
                Some(id) => parent = id,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            let _ = lib.add_folder_to_album(*fid, parent);
        }
    }
}
