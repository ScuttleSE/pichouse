//! The "New folders" tree logic.

#[path = "nftree.rs"]
#[allow(dead_code)]
mod nftree_impl;

pub use nftree_impl::{build, NfNode, NFDIR_PREFIX, NFPARENT_PREFIX};

use pichouse::model::{Album, Folder};
use std::{collections::HashMap, path::Path};

/// Keep paths in the node IDs. Only the labels follow the album tree.
pub fn header_labels(
    headers: &[NfNode],
    roots: &[String],
    albums: &[Album],
    folders: &HashMap<i64, Vec<Folder>>,
) -> HashMap<String, String> {
    if headers.is_empty() {
        return HashMap::new();
    }
    let by_id: HashMap<_, _> = albums.iter().map(|a| (a.id, a)).collect();
    let mut direct = HashMap::new();
    let mut inferred: HashMap<&Path, Option<i64>> = HashMap::new();
    for (&album, files) in folders {
        for f in files {
            let path = Path::new(&f.path);
            direct.insert(path, (album, f.name.as_str()));
            // A directory without its own files can have several filed children.
            // Use their album only when they agree about the parent.
            let mut id = album;
            for parent in path.ancestors().skip(1) {
                let Some(a) = by_id.get(&id) else { break };
                let entry = inferred.entry(parent).or_insert(Some(id));
                if *entry != Some(id) {
                    *entry = None;
                }
                id = a.parent_id;
            }
        }
    }
    let mut labels = HashMap::new();
    for header in headers {
        let path = Path::new(&header.path);
        let mut parts = Vec::new();
        let mut id = if let Some(&(id, name)) = direct.get(path) {
            if !name.is_empty() && by_id.get(&id).is_some_and(|a| a.name != name) {
                parts.push(name);
            }
            id
        } else {
            inferred.get(path).copied().flatten().unwrap_or(0)
        };
        while let Some(album) = by_id.get(&id) {
            parts.push(&album.name);
            id = album.parent_id;
            if parts.len() > albums.len() {
                break;
            }
        }
        parts.reverse();
        let label = if parts.is_empty() {
            relative_label(path, roots)
        } else {
            parts.join(" → ")
        };
        labels.insert(header.path.clone(), label);
    }
    labels
}

fn relative_label(path: &Path, roots: &[String]) -> String {
    let root = roots
        .iter()
        .map(Path::new)
        .filter(|r| path.starts_with(r))
        .max_by_key(|r| r.components().count());
    if let Some(relative) = root.and_then(|r| path.strip_prefix(r).ok()) {
        if !relative.as_os_str().is_empty() {
            return relative
                .iter()
                .map(|s| s.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" → ");
        }
    }
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Library".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_follow_album_names_and_keep_disk_ids() {
        let albums = [
            Album {
                id: 1,
                name: "Travel".into(),
                ..Default::default()
            },
            Album {
                id: 2,
                parent_id: 1,
                name: "Europe".into(),
                ..Default::default()
            },
        ];
        let roots = vec!["/nas/photos".into()];
        let path = "/nas/photos/old/Spain";
        let new = [(3, format!("{path}/Madrid"))];
        let tree = build(&new, &[path.into()], &roots);
        let folder = Folder {
            path: path.into(),
            name: "Spain".into(),
            ..Default::default()
        };
        let folders = HashMap::from([(2, vec![folder])]);
        assert_eq!(
            header_labels(&tree, &roots, &albums, &folders)[path],
            "Travel → Europe → Spain"
        );
        assert_eq!(tree[0].id, format!("nfparent:{path}"));
        assert_eq!(tree[0].children[0].id, "folder:3");
    }

    #[test]
    fn synthetic_headers_require_consistent_membership() {
        let albums = [
            Album {
                id: 1,
                name: "Trips".into(),
                ..Default::default()
            },
            Album {
                id: 2,
                name: "Family".into(),
                ..Default::default()
            },
        ];
        let roots = vec!["/nas".into(), "/nas/photos".into()];
        let parent = "/nas/photos/old/events";
        let a = format!("{parent}/a");
        let tree = build(
            &[(3, format!("{parent}/new"))],
            std::slice::from_ref(&a),
            &roots,
        );
        let mut folders = HashMap::from([(
            1,
            vec![Folder {
                path: a,
                ..Default::default()
            }],
        )]);
        assert_eq!(
            header_labels(&tree, &roots, &albums, &folders)[parent],
            "Trips"
        );
        folders.insert(
            2,
            vec![Folder {
                path: format!("{parent}/b"),
                ..Default::default()
            }],
        );
        assert_eq!(
            header_labels(&tree, &roots, &albums, &folders)[parent],
            "old → events"
        );
        assert_eq!(relative_label(Path::new("/nas/photos"), &roots), "photos");
    }
}
