use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Group {
    Local,
    Virtual,
}

impl Key {
    pub(super) fn group(&self) -> Option<Group> {
        match self {
            Key::Album(_) | Key::Folder(_) | Key::NfDir(_) | Key::NfParent(_) => Some(Group::Local),
            Key::VAlbum(_) => Some(Group::Virtual),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Selection {
    pub keys: HashSet<Key>,
    anchor: Option<Key>,
}

impl Selection {
    pub fn select(&mut self, rows: &[Row], ix: usize, ctrl: bool, shift: bool) {
        let key = &rows[ix].key;
        let group = key.group();
        if !ctrl || group.is_none() || self.keys.iter().any(|k| k.group() != group) {
            self.keys.clear();
        }
        if shift && group.is_some() {
            if let Some(start) = rows
                .iter()
                .position(|r| Some(&r.key) == self.anchor.as_ref() && r.key.group() == group)
            {
                for row in &rows[start.min(ix)..=start.max(ix)] {
                    if row.key.group() == group {
                        self.keys.insert(row.key.clone());
                    }
                }
                return;
            }
        }
        self.anchor = Some(key.clone());
        if !self.keys.insert(key.clone()) {
            self.keys.remove(key);
        }
    }

    pub fn retain_visible(&mut self, rows: &[Row]) {
        if self.keys.is_empty() && self.anchor.is_none() {
            return;
        }
        let visible: HashSet<_> = rows.iter().map(|r| &r.key).collect();
        self.keys.retain(|key| visible.contains(key));
        self.anchor = self.anchor.take().filter(|key| visible.contains(key));
    }

    // A move already includes the descendants of each selected parent.
    pub fn roots(&self, rows: &[Row]) -> Vec<DragKey> {
        let mut roots = Vec::new();
        let mut depth = usize::MAX;
        for row in rows {
            if row.depth > depth {
                continue;
            }
            depth = usize::MAX;
            if self.keys.contains(&row.key) {
                if let Some(key) = row.key.drag() {
                    roots.push(key);
                    depth = row.depth;
                }
            }
        }
        roots
    }
}

pub(super) fn mi(
    sb: &WeakEntity<Sidebar>,
    label: impl Into<SharedString>,
    f: impl Fn(&mut Sidebar, &mut Window, &mut Context<Sidebar>) + 'static,
) -> PopupMenuItem {
    let sb = sb.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        let _ = sb.update(cx, |s, cx| f(s, window, cx));
    })
}

impl TreeData {
    // Reject the entire move if any selected album contains the destination.
    fn blocked_targets(&self, keys: &[DragKey], virtuals: bool) -> HashSet<i64> {
        let children = if virtuals {
            &self.valbum_kids
        } else {
            &self.album_kids
        };
        let mut pending: Vec<_> = keys
            .iter()
            .filter_map(|k| match k {
                DragKey::Album(id) | DragKey::VAlbum(id) => Some(*id),
                _ => None,
            })
            .collect();
        let mut blocked = HashSet::new();
        while let Some(id) = pending.pop() {
            if blocked.insert(id) {
                pending.extend(children.get(&id).into_iter().flatten().copied());
            }
        }
        blocked
    }
}

impl Sidebar {
    pub(super) fn move_selection(
        &mut self,
        keys: &[DragKey],
        target: Target,
        cx: &mut Context<Self>,
    ) {
        let (dest, virtuals) = match target {
            Target::Album(id) => (id, false),
            Target::AlbumsRoot => (0, false),
            Target::VAlbum(id) => (id, true),
            Target::VRoot => (0, true),
            _ => return,
        };
        let compatible = keys.iter().all(|key| match key {
            DragKey::Album(_) => !virtuals,
            DragKey::VAlbum(_) => virtuals,
            DragKey::Folder(_) | DragKey::NfDir(_) | DragKey::NfParent(_) => !virtuals && dest != 0,
            _ => false,
        });
        if keys.is_empty()
            || !compatible
            || self.data.blocked_targets(keys, virtuals).contains(&dest)
        {
            return;
        }
        let mut folders = Vec::new();
        for key in keys {
            let result = match key {
                DragKey::Album(id) => self.shared.lib.set_album_parent(*id, dest),
                DragKey::VAlbum(id) => self.shared.lib.set_virtual_album_parent(*id, dest),
                _ => {
                    folders.push(key.clone());
                    continue;
                }
            };
            if let Err(e) = result {
                log::warn!("Cannot move album: {e}");
            }
        }
        if !folders.is_empty() {
            self.move_nodes(&folders, dest, cx);
        } else {
            if dest != 0 {
                self.expand(if virtuals {
                    Key::VAlbum(dest)
                } else {
                    Key::Album(dest)
                });
            }
            self.changed(cx);
        }
    }

    pub(super) fn selection_menu(
        sb: WeakEntity<Self>,
        mut menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(entity) = sb.upgrade() else {
            return menu;
        };
        let s = entity.read(cx);
        let keys = Rc::new(s.selection.roots(&s.rows));
        if let Some(scopes) = s.selection.keys.iter().map(Key::fingerprint_scope).collect::<Option<Vec<_>>>() {
            menu = menu.item(mi(&sb, "Generate Stash fingerprints", move |_, _, cx| {
                cx.emit(SidebarEvent::GenerateFingerprints(scopes.clone()));
            }));
        }
        let virtuals = matches!(keys.first(), Some(DragKey::VAlbum(_)));
        let only_albums = s
            .selection
            .keys
            .iter()
            .all(|k| matches!(k, Key::Album(_) | Key::VAlbum(_)));
        let only_folders = s.selection.keys.iter().all(|k| matches!(k, Key::Folder(_)));
        let albums: Vec<_> = keys
            .iter()
            .filter_map(|k| match k {
                DragKey::Album(id) | DragKey::VAlbum(id) => Some(*id),
                _ => None,
            })
            .collect();
        let mut folders = Vec::new();
        for row in &s.rows {
            if !s.selection.keys.contains(&row.key) {
                continue;
            }
            if let Key::Folder(id) = row.key {
                folders.push(id);
            }
        }
        let assigned = only_folders && folders.iter().all(|id| !s.data.unassigned.contains(id));
        let blocked = s.data.blocked_targets(&keys, virtuals);
        let mut destinations = s.album_paths_for(virtuals);
        destinations.retain(|(id, _)| !blocked.contains(id));
        if only_folders {
            menu = Self::folder_album_menu(&sb, menu, folders.clone());
        }
        if keys
            .iter()
            .all(|k| matches!(k, DragKey::Album(_) | DragKey::VAlbum(_)))
        {
            destinations.insert(0, (0, "Top level".into()));
        }
        if !destinations.is_empty() {
            let sb = sb.clone();
            menu = menu.submenu("Move to Album", window, cx, move |mut sub, _, _| {
                sub = sub.max_h(px(360.)).scrollable(true);
                for (id, label) in &destinations {
                    let target = match (virtuals, *id) {
                        (true, 0) => Target::VRoot,
                        (false, 0) => Target::AlbumsRoot,
                        (true, id) => Target::VAlbum(id),
                        (false, id) => Target::Album(id),
                    };
                    let keys = keys.clone();
                    sub = sub.item(mi(&sb, label.clone(), move |s, _, cx| {
                        s.move_selection(&keys, target, cx)
                    }));
                }
                sub
            });
        } else {
            menu = menu.item(mi(&sb, "New Album…", |s, w, cx| {
                s.prompt_create_album(0, w, cx)
            }));
        }
        if assigned {
            let ids = folders.clone();
            menu = menu.item(mi(&sb, "Remove from Album", move |s, _, cx| {
                for id in &ids {
                    let _ = s.shared.lib.remove_folder_from_album(*id);
                }
                s.changed(cx);
            }));
        }
        if only_folders {
            for (rescan, label) in [
                (false, "Scan unfinished thumbnails"),
                (true, "Rescan all thumbnails"),
            ] {
                let ids = folders.clone();
                menu = menu.item(mi(&sb, label, move |_, _, cx| {
                    for &id in &ids {
                        cx.emit(if rescan {
                            SidebarEvent::RescanFolder(id)
                        } else {
                            SidebarEvent::EnrichFolder(id)
                        });
                    }
                }));
            }
        }
        if !virtuals && (only_folders || only_albums) {
            for (rescan, label) in [(false, "Scan faces"), (true, "Rescan faces")] {
                let ids = folders.clone();
                let albums = albums.clone();
                menu = menu.item(mi(&sb, label, move |s, _, cx| {
                    let mut folders = ids.clone();
                    let mut todo = albums.clone();
                    while let Some(id) = todo.pop() {
                        folders.extend(
                            s.data
                                .album_folders
                                .get(&id)
                                .into_iter()
                                .flatten()
                                .map(|f| f.id),
                        );
                        todo.extend(s.data.album_kids.get(&id).into_iter().flatten().copied());
                    }
                    cx.emit(SidebarEvent::ScanFaces {
                        album: None,
                        folders,
                        rescan,
                    });
                }));
            }
        }
        if only_albums && !virtuals {
            for (style, label) in [
                (true, "Assign to Character (one-face photos)…"),
                (false, "Assign to Person (one-face photos)…"),
            ] {
                let albums = albums.clone();
                menu = menu.item(mi(&sb, label, move |_, _, cx| {
                    cx.emit(SidebarEvent::QuickAssign {
                        albums: albums.clone(),
                        style,
                    })
                }));
            }
            let ids: Vec<_> = entity
                .read(cx)
                .selection
                .keys
                .iter()
                .filter_map(|k| {
                    if let Key::Album(id) = k {
                        Some(*id)
                    } else {
                        None
                    }
                })
                .collect();
            for (squash, label) in [(true, "Squash Albums"), (false, "Unsquash Albums")] {
                let ids = ids.clone();
                menu = menu.item(mi(&sb, label, move |s, _, cx| {
                    for &id in &ids {
                        let _ = s.shared.lib.set_album_squashed(id, squash);
                    }
                    s.changed(cx);
                }));
            }
            let owner = sb.clone();
            menu = menu.submenu("Face type", window, cx, move |mut sub, _, _| {
                for (kind, label) in [
                    (AlbumKind::Inherit, "Inherit from parent"),
                    (AlbumKind::Photo, "Photo"),
                    (AlbumKind::Art, "Art"),
                ] {
                    let ids = ids.clone();
                    sub = sub.item(mi(&owner, label, move |s, _, cx| {
                        for &id in &ids {
                            let _ = s.shared.lib.set_album_kind(id, kind as i64);
                        }
                        s.reload(cx);
                    }));
                }
                sub
            });
        }
        if only_albums {
            let count = entity.read(cx).selection.keys.len();
            menu = menu.item(mi(&sb,"Delete Albums…",move |_,window,cx| {
                let owner = cx.entity().downgrade();
                let ids = albums.clone();
                let text = format!("Delete {count} selected albums and their sub-albums? Files on disk will remain unchanged.");
                confirm_dialog(window,cx,"Delete Albums",text,"Delete",Rc::new(move |_,cx| {
                    let _ = owner.update(cx,|s,cx| {
                        for &id in &ids {
                            let result = if virtuals {s.shared.lib.delete_virtual_album(id)} else {s.shared.lib.delete_album(id)};
                            if let Err(e) = result { log::warn!("Cannot delete album: {e}"); }
                        }
                        s.changed(cx);
                    });
                }));
            }));
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::{DragKey, Key, Row, Selection, TreeData};

    fn row(key: Key, depth: usize) -> Row {
        Row {
            key,
            depth,
            label: String::new(),
            count: None,
            has_children: false,
            source: None,
            dir: None,
            nav: None,
        }
    }

    #[test]
    fn toggle_and_extend_visible_rows() {
        let rows = (1..=6)
            .map(|id| row(Key::Folder(id), 1))
            .collect::<Vec<_>>();
        let mut s = Selection::default();
        s.select(&rows, 0, false, false);
        s.select(&rows, 4, true, false);
        s.select(&rows, 2, true, true);
        assert_eq!(s.roots(&rows), [1, 3, 4, 5].map(DragKey::Folder));
        s.select(&rows, 5, false, true);
        assert_eq!(s.roots(&rows), [5, 6].map(DragKey::Folder));
        s.select(&rows, 4, true, false);
        assert_eq!(s.roots(&rows), [DragKey::Folder(6)]);
        s.select(&rows, 1, false, false);
        assert_eq!(s.roots(&rows), [DragKey::Folder(2)]);
    }

    #[test]
    fn mixed_selection_preserves_selected_subtrees() {
        let rows = [
            row(Key::NfParent("/new".into()), 1),
            row(Key::NfDir("/new/a".into()), 2),
            row(Key::Folder(1), 3),
            row(Key::Header("Albums"), 0),
            row(Key::Album(2), 1),
            row(Key::Album(3), 2),
            row(Key::Folder(4), 3),
            row(Key::Folder(5), 1),
        ];
        let mut s = Selection::default();
        s.select(&rows, 1, false, false);
        s.select(&rows, 7, false, true);
        assert_eq!(s.keys.len(), 6);
        assert_eq!(
            s.roots(&rows),
            [
                DragKey::NfDir("/new/a".into()),
                DragKey::Album(2),
                DragKey::Folder(5)
            ]
        );
        s.select(&rows, 0, true, false);
        assert_eq!(s.roots(&rows)[0], DragKey::NfParent("/new".into()));
        s.retain_visible(&rows[3..]);
        assert_eq!(s.keys.len(), 4);
        assert!(s.anchor.is_none());
    }

    #[test]
    fn virtual_albums_and_navigation_do_not_mix_with_folders() {
        let rows = [
            row(Key::Folder(1), 1),
            row(Key::VAlbum(2), 1),
            row(Key::VAlbum(3), 1),
            row(Key::NewFiles, 0),
        ];
        let mut s = Selection::default();
        s.select(&rows, 0, false, false);
        s.select(&rows, 1, true, false);
        s.select(&rows, 2, false, true);
        assert_eq!(s.roots(&rows), [DragKey::VAlbum(2), DragKey::VAlbum(3)]);
        s.select(&rows, 3, true, false);
        assert_eq!(s.keys.len(), 1);
        assert!(s.keys.contains(&Key::NewFiles));
    }

    #[test]
    fn move_excludes_all_selected_trees() {
        let mut d = TreeData::default();
        d.album_kids.insert(1, vec![2]);
        d.album_kids.insert(2, vec![3]);
        d.album_kids.insert(5, vec![6]);
        d.valbum_kids.insert(1, vec![8]);
        let keys = [DragKey::Album(1), DragKey::Album(5), DragKey::Folder(7)];
        assert_eq!(d.blocked_targets(&keys, false), [1, 2, 3, 5, 6].into());
        assert_eq!(
            d.blocked_targets(&[DragKey::VAlbum(1)], true),
            [1, 8].into()
        );
    }
}
