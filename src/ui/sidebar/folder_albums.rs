use super::*;

/// The top level is the common parent of folders in separate album trees.
fn common_parent(albums: &[Album], folders: &[(i64, i64)]) -> i64 {
    let parents: HashMap<_, _> = albums.iter().map(|a| (a.id, a.parent_id)).collect();
    let mut common = Vec::new();
    for (index, &(_, mut id)) in folders.iter().enumerate() {
        let mut path = Vec::new();
        while id != 0 && path.len() < parents.len() {
            let Some(&parent) = parents.get(&id) else {
                return 0;
            };
            path.push(id);
            id = parent;
        }
        path.reverse();
        if index == 0 {
            common = path;
        } else {
            let length = common.iter().zip(&path).take_while(|(a, b)| a == b).count();
            common.truncate(length);
        }
        if common.is_empty() {
            return 0;
        }
    }
    common.last().copied().unwrap_or(0)
}

impl Sidebar {
    pub(super) fn folder_album_menu(
        sb: &WeakEntity<Self>,
        menu: PopupMenu,
        ids: Vec<i64>,
    ) -> PopupMenu {
        if ids.len() == 1 {
            return menu.item(mi(sb, "Create Album from Folder", move |s, _, cx| {
                let folders = s.folder_parents(&ids);
                s.create_folder_albums(folders, None, cx);
            }));
        }
        let separate = ids.clone();
        menu.item(mi(sb, "Create One Album per Folder", move |s, _, cx| {
            let folders = s.folder_parents(&separate);
            s.create_folder_albums(folders, None, cx);
        }))
        .item(mi(
            sb,
            "Create One Album for All Folders…",
            move |s, window, cx| {
                let folders = s.folder_parents(&ids);
                let parent = common_parent(&s.data.albums, &folders);
                let destination = s
                    .album_paths_for(false)
                    .into_iter()
                    .find(|(id, _)| *id == parent)
                    .map(|(_, name)| name)
                    .unwrap_or_else(|| "Top level".into());
                let owner = cx.entity().downgrade();
                input_dialog(
                    window,
                    cx,
                    format!("New Album in {destination}"),
                    "Create",
                    String::new(),
                    Rc::new(move |name, cx| {
                        let _ = owner.update(cx, |s, cx| {
                            s.create_folder_albums(folders.clone(), Some((name, parent)), cx)
                        });
                    }),
                );
            },
        ))
    }

    fn folder_parents(&self, ids: &[i64]) -> Vec<(i64, i64)> {
        let parents: HashMap<_, _> = self
            .data
            .album_folders
            .iter()
            .flat_map(|(&album, folders)| folders.iter().map(move |f| (f.id, album)))
            .collect();
        ids.iter()
            .map(|&id| (id, parents.get(&id).copied().unwrap_or(0)))
            .collect()
    }

    fn create_folder_albums(
        &mut self,
        folders: Vec<(i64, i64)>,
        shared: Option<(String, i64)>,
        cx: &mut Context<Self>,
    ) {
        let lib = self.shared.lib.clone();
        let work = cx.background_executor().spawn(async move {
            lib.create_albums_for_folders(
                &folders,
                shared.as_ref().map(|(name, id)| (name.as_str(), *id)),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |s, cx| match result {
                Ok(created) => {
                    s.expanded.insert(Key::Header("Albums"));
                    s.expanded.extend(created.into_iter().map(Key::Album));
                    s.save_expansion();
                    s.changed(cx);
                }
                Err(e) => {
                    log::warn!("Cannot create albums: {e}");
                    cx.emit(SidebarEvent::Status(
                        "Cannot create albums. No folders changed.".into(),
                    ));
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{common_parent, Album};

    #[test]
    fn shared_album_uses_nearest_common_parent() {
        let albums = [(1, 0), (2, 1), (3, 1), (4, 0)].map(|(id, parent_id)| Album {
            id,
            parent_id,
            ..Default::default()
        });
        assert_eq!(common_parent(&albums, &[(10, 2), (11, 2)]), 2);
        assert_eq!(common_parent(&albums, &[(10, 2), (11, 3), (12, 1)]), 1);
        assert_eq!(common_parent(&albums, &[(10, 2), (11, 4)]), 0);
        assert_eq!(common_parent(&albums, &[(10, 0), (11, 2)]), 0);
    }
}
