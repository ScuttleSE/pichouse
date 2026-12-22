//! The face and character items of the grid context menu.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use crate::grid::{Grid, GridEvent, Source};
use crate::Shared;

/// The data that each menu item needs.
#[derive(Clone)]
struct Ctx {
    grid: WeakEntity<Grid>,
    shared: Arc<Shared>,
    /// The selected photo ids.
    ids: Vec<i64>,
    source: Option<Source>,
}

impl Ctx {
    /// Reload the grid and the sidebar after a face change.
    fn changed(&self, cx: &mut App) {
        if let Some(g) = self.grid.upgrade() {
            g.update(cx, |g, cx| {
                g.reload(cx);
                cx.emit(GridEvent::LibraryChanged);
            });
        }
    }

    fn status(&self, msg: String, cx: &mut App) {
        if let Some(g) = self.grid.upgrade() {
            g.update(cx, |_, cx| cx.emit(GridEvent::Status(msg)));
        }
    }

    /// Show a DB error in the status bar. Return true when there was one.
    fn failed<T, E: std::fmt::Display>(&self, r: Result<T, E>, cx: &mut App) -> bool {
        match r {
            Ok(_) => false,
            Err(e) => {
                log::warn!("grid menu: {e}");
                self.status(format!("Error: {e}"), cx);
                true
            }
        }
    }

    /// The on_done callback of a dialog: reload the grid and the sidebar.
    fn done(&self) -> impl Fn(&mut Window, &mut App) + 'static {
        let me = self.clone();
        move |_, cx| me.changed(cx)
    }
}

/// Add an item that runs `f` with the menu context.
fn item(
    menu: PopupMenu,
    ctx: &Ctx,
    label: impl Into<SharedString>,
    f: impl Fn(&Ctx, &mut Window, &mut App) + 'static,
) -> PopupMenu {
    let ctx = ctx.clone();
    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| f(&ctx, window, cx)))
}

/// Add the face items for the selection. `ids` must not be empty.
pub fn append(grid: &WeakEntity<Grid>, shared: Arc<Shared>, ids: Vec<i64>, source: Option<Source>, menu: PopupMenu) -> PopupMenu {
    let ctx = Ctx { grid: grid.clone(), shared, ids, source: source.clone() };
    let mut m = menu.separator();
    let single = ctx.ids.len() == 1;
    match source {
        Some(Source::Person(pid)) => {
            if single {
                m = item(m, &ctx, "Set face as thumbnail", move |c, _, cx| set_cover(c, false, pid, cx));
            }
            m = item(m, &ctx, "Move to another person…", |c, w, cx| assign_dialog(c, false, w, cx));
            m = item(m, &ctx, "Remove from this person", move |c, _, cx| remove(c, false, pid, false, cx));
            m = item(m, &ctx, "Not this person (ban)", move |c, _, cx| remove(c, false, pid, true, cx));
            m = item(m, &ctx, "Ignore these faces", |c, _, cx| ignore(c, cx));
            m = recent(m, &ctx, false, Some(pid));
        }
        Some(Source::Cluster(cid)) => {
            m = item(m, &ctx, "Remove from this group", move |c, _, cx| remove_cluster(c, false, cid, cx));
            m = item(m, &ctx, "Assign to person…", |c, w, cx| assign_dialog(c, false, w, cx));
            m = item(m, &ctx, "Assign faces one by one…", |c, w, cx| one_by_one(c, false, w, cx));
            m = item(m, &ctx, "Ignore these faces", |c, _, cx| ignore(c, cx));
            m = recent(m, &ctx, false, None);
        }
        Some(Source::Character(chid)) => {
            if single {
                m = item(m, &ctx, "Set face as thumbnail", move |c, _, cx| set_cover(c, true, chid, cx));
            }
            m = item(m, &ctx, "Move to another character…", |c, w, cx| assign_dialog(c, true, w, cx));
            m = item(m, &ctx, "Remove from this character", move |c, _, cx| remove(c, true, chid, false, cx));
            m = item(m, &ctx, "Not this character (ban)", move |c, _, cx| remove(c, true, chid, true, cx));
            m = item(m, &ctx, "Ignore these faces", |c, _, cx| ignore(c, cx));
            m = recent(m, &ctx, true, Some(chid));
        }
        Some(Source::StyleCluster(cid)) => {
            m = item(m, &ctx, "Remove from this group", move |c, _, cx| remove_cluster(c, true, cid, cx));
            m = item(m, &ctx, "Assign to character…", |c, w, cx| assign_dialog(c, true, w, cx));
            m = item(m, &ctx, "Assign faces one by one…", |c, w, cx| one_by_one(c, true, w, cx));
            m = item(m, &ctx, "Ignore these faces", |c, _, cx| ignore(c, cx));
            m = recent(m, &ctx, true, None);
        }
        Some(Source::Ignored(style)) => {
            m = item(m, &ctx, "Un-ignore these faces", move |c, _, cx| unignore(c, style, cx));
        }
        Some(_) => {
            m = item(m, &ctx, "Assign to Character (one-face photos)…", |c, w, cx| quick_assign(c, true, w, cx));
            m = item(m, &ctx, "Assign to Person (one-face photos)…", |c, w, cx| quick_assign(c, false, w, cx));
            m = item(m, &ctx, "Assign character faces one by one…", |c, w, cx| one_by_one(c, true, w, cx));
            m = item(m, &ctx, "Assign person faces one by one…", |c, w, cx| one_by_one(c, false, w, cx));
            m = item(m, &ctx, "Ignore unassigned faces", |c, _, cx| ignore(c, cx));
        }
        None => {}
    }
    m
}

/// The face ids of the selected photos that belong to the current group.
/// Other faces in the same photos are not included.
fn group_face_ids(c: &Ctx, style: bool) -> Result<Vec<i64>, String> {
    let lib = &c.shared.lib;
    let set: HashSet<i64> = c.ids.iter().copied().collect();
    let e = |e: pichouse::db::Error| e.to_string();
    let mut out = Vec::new();
    match (&c.source, style) {
        (Some(Source::StyleCluster(cid)), true) => out.extend(
            lib.unassigned_style_faces_in_cluster(*cid).map_err(e)?.into_iter().filter(|f| set.contains(&f.photo_id)).map(|f| f.id),
        ),
        (Some(Source::Character(ch)), true) => {
            for &pid in &c.ids {
                out.extend(lib.style_faces_for_photo(pid).map_err(e)?.into_iter().filter(|f| f.character_id == *ch).map(|f| f.id));
            }
        }
        (Some(Source::Cluster(cid)), false) => out.extend(
            lib.unassigned_faces_in_cluster(*cid).map_err(e)?.into_iter().filter(|f| set.contains(&f.photo_id)).map(|f| f.id),
        ),
        (Some(Source::Person(p)), false) => {
            for &pid in &c.ids {
                out.extend(lib.faces_for_photo(pid).map_err(e)?.into_iter().filter(|f| f.person_id == *p).map(|f| f.id));
            }
        }
        _ => {}
    }
    Ok(out)
}

/// The current person or character, which the dialog leaves out.
fn current_owner(c: &Ctx) -> Option<i64> {
    match c.source {
        Some(Source::Person(id)) | Some(Source::Character(id)) => Some(id),
        _ => None,
    }
}

fn assign_dialog(c: &Ctx, style: bool, window: &mut Window, cx: &mut App) {
    let fids = match group_face_ids(c, style) {
        Ok(f) => f,
        Err(e) => return c.status(format!("Error: {e}"), cx),
    };
    log::debug!("grid menu: assign {} faces, style = {style}", fids.len());
    if fids.is_empty() {
        return;
    }
    let n = c.ids.len();
    if style {
        crate::characters::assign_photos_to_character_dialog(c.shared.clone(), fids, n, current_owner(c), c.done(), window, cx);
    } else {
        crate::people::assign_photos_to_person_dialog(c.shared.clone(), fids, n, current_owner(c), c.done(), window, cx);
    }
}

/// Remove or ban the selected photos from a person or a character.
fn remove(c: &Ctx, style: bool, owner: i64, ban: bool, cx: &mut App) {
    let lib = &c.shared.lib;
    for &pid in &c.ids {
        let r = match (style, ban) {
            (true, false) => lib.remove_photo_from_character(pid, owner),
            (true, true) => lib.ban_photo_from_character(pid, owner),
            (false, false) => lib.remove_photo_from_person(pid, owner),
            (false, true) => lib.ban_photo_from_person(pid, owner),
        };
        if c.failed(r, cx) {
            break;
        }
    }
    c.changed(cx);
}

fn remove_cluster(c: &Ctx, style: bool, cluster: i64, cx: &mut App) {
    let lib = &c.shared.lib;
    let r = if style {
        lib.move_photos_to_new_style_cluster(&c.ids, cluster)
    } else {
        lib.move_photos_to_new_cluster(&c.ids, cluster)
    };
    c.failed(r, cx);
    c.changed(cx);
}

fn set_cover(c: &Ctx, style: bool, owner: i64, cx: &mut App) {
    let lib = &c.shared.lib;
    let Some(&pid) = c.ids.first() else { return };
    let fid = if style {
        lib.style_faces_for_photo(pid).unwrap_or_default().into_iter().find(|f| f.character_id == owner).map(|f| f.id)
    } else {
        lib.faces_for_photo(pid).unwrap_or_default().into_iter().find(|f| f.person_id == owner).map(|f| f.id)
    };
    let Some(fid) = fid else { return };
    let r = if style { lib.set_character_cover(owner, fid) } else { lib.set_person_cover(owner, fid) };
    if !c.failed(r, cx) {
        c.changed(cx);
    }
}

fn ignore(c: &Ctx, cx: &mut App) {
    let lib = &c.shared.lib;
    let ids = Some(c.ids.as_slice());
    let r = match c.source {
        Some(Source::Person(p)) => lib.ignore_faces(Some(p), None, ids),
        Some(Source::Cluster(cl)) => lib.ignore_faces(None, Some(cl), ids),
        Some(Source::Character(ch)) => lib.ignore_style_faces(Some(ch), None, ids),
        Some(Source::StyleCluster(cl)) => lib.ignore_style_faces(None, Some(cl), ids),
        // A normal album: ignore the unassigned faces. Assigned faces stay.
        _ => lib.ignore_faces(None, None, ids).and_then(|_| lib.ignore_style_faces(None, None, ids)),
    };
    c.failed(r, cx);
    c.changed(cx);
}

fn unignore(c: &Ctx, style: bool, cx: &mut App) {
    let lib = &c.shared.lib;
    let r = if style { lib.unignore_style_faces_in_photos(&c.ids) } else { lib.unignore_faces_in_photos(&c.ids) };
    if !c.failed(r, cx) {
        if let Some(g) = c.grid.upgrade() {
            g.update(cx, |_, cx| cx.emit(GridEvent::Regroup(style)));
        }
    }
    c.changed(cx);
}

/// Add up to 3 "Assign to <name>" items for the recent characters or
/// persons. Leave out `current` and deleted ids.
fn recent(menu: PopupMenu, c: &Ctx, style: bool, current: Option<i64>) -> PopupMenu {
    let lib = &c.shared.lib;
    let (key, names): (&str, HashMap<i64, String>) = if style {
        (
            pichouse::db::RECENT_CHARACTERS_KEY,
            lib.characters().unwrap_or_default().into_iter().map(|(x, _)| (x.id, x.name)).collect(),
        )
    } else {
        (
            pichouse::db::RECENT_PERSONS_KEY,
            lib.persons().unwrap_or_default().into_iter().map(|(x, _)| (x.id, x.name)).collect(),
        )
    };
    let mut m = menu;
    let mut first = true;
    for id in lib.recent_ids(key) {
        let Some(name) = names.get(&id).filter(|_| Some(id) != current) else { continue };
        if first {
            m = m.separator().label("Recent");
            first = false;
        }
        m = item(m, c, format!("Assign to {name}"), move |c, _, cx| assign_recent(c, style, id, cx));
    }
    m
}

/// Move the faces of the current group to a recent person or character.
fn assign_recent(c: &Ctx, style: bool, target: i64, cx: &mut App) {
    let fids = match group_face_ids(c, style) {
        Ok(f) => f,
        Err(e) => return c.status(format!("Error: {e}"), cx),
    };
    let lib = &c.shared.lib;
    for &fid in &fids {
        let r = if style { lib.set_style_face_character(fid, target) } else { lib.set_face_person(fid, target) };
        if c.failed(r, cx) {
            return c.changed(cx);
        }
    }
    if let Some(&first) = fids.first() {
        let _ = if style { lib.set_character_cover_if_unset(target, first) } else { lib.set_person_cover_if_unset(target, first) };
    }
    c.status(format!("Assigned {} faces.", fids.len()), cx);
    c.changed(cx);
}

/// Open the per-face dialog for each selected photo with unassigned faces,
/// one photo after the other. In a cluster view, use only the photos of
/// that cluster.
fn one_by_one(c: &Ctx, style: bool, window: &mut Window, cx: &mut App) {
    let lib = &c.shared.lib;
    let set: HashSet<i64> = c.ids.iter().copied().collect();
    let photos: BTreeSet<i64> = match c.source {
        Some(Source::Cluster(cl)) if !style => {
            lib.unassigned_faces_in_cluster(cl).unwrap_or_default().iter().map(|f| f.photo_id).filter(|p| set.contains(p)).collect()
        }
        Some(Source::StyleCluster(cl)) if style => lib
            .unassigned_style_faces_in_cluster(cl)
            .unwrap_or_default()
            .iter()
            .map(|f| f.photo_id)
            .filter(|p| set.contains(p))
            .collect(),
        _ => set.into_iter().collect(),
    };
    let mut groups = VecDeque::new();
    for pid in photos {
        let g: Vec<i64> = if style {
            lib.style_faces_for_photo(pid).unwrap_or_default().into_iter().filter(|f| f.character_id == 0).map(|f| f.id).collect()
        } else {
            lib.faces_for_photo(pid).unwrap_or_default().into_iter().filter(|f| f.person_id == 0).map(|f| f.id).collect()
        };
        if !g.is_empty() {
            groups.push_back(g);
        }
    }
    log::debug!("grid menu: one by one, {} photos, style = {style}", groups.len());
    if groups.is_empty() {
        return c.status("No unassigned faces in the selection.".into(), cx);
    }
    next_photo(Rc::new(c.clone()), style, groups, Vec::new(), window, cx);
}

/// Open the per-face dialog for the next photo. The dialog close opens the
/// dialog of the photo after it.
fn next_photo(
    c: Rc<Ctx>,
    style: bool,
    mut groups: VecDeque<Vec<i64>>,
    preselect: Vec<Option<i64>>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(fids) = groups.pop_front() else { return };
    let on_closed = {
        let c = c.clone();
        move |resolved: Vec<Option<i64>>, window: &mut Window, cx: &mut App| {
            next_photo(c.clone(), style, groups.clone(), resolved, window, cx)
        }
    };
    if style {
        crate::characters::assign_style_faces_per_face_dialog(c.shared.clone(), fids, preselect, c.done(), on_closed, window, cx);
    } else {
        crate::people::assign_faces_per_face_dialog(c.shared.clone(), fids, preselect, c.done(), on_closed, window, cx);
    }
}

/// Quick assignment of a photo-id list from outside the grid menu, for
/// example from the sidebar album menu.
pub fn quick_assign_ids(grid: WeakEntity<Grid>, shared: Arc<Shared>, ids: Vec<i64>, style: bool, window: &mut Window, cx: &mut App) {
    if ids.is_empty() {
        return;
    }
    let c = Ctx { grid, shared, ids, source: None };
    quick_assign(&c, style, window, cx);
}

/// Quick assignment: put the face of each photo with exactly one face into
/// one batch and open the assign dialog for it. After the dialog, select
/// the photos with more than one face.
fn quick_assign(c: &Ctx, style: bool, window: &mut Window, cx: &mut App) {
    let lib = &c.shared.lib;
    let mut per_photo: HashMap<i64, Vec<i64>> = HashMap::new();
    for chunk in c.ids.chunks(900) {
        let pairs: Vec<(i64, i64)> = if style {
            lib.style_faces_for_photos(chunk).unwrap_or_default().into_iter().map(|f| (f.photo_id, f.id)).collect()
        } else {
            lib.faces_for_photos(chunk).unwrap_or_default().into_iter().map(|f| (f.photo_id, f.id)).collect()
        };
        for (pid, fid) in pairs {
            per_photo.entry(pid).or_default().push(fid);
        }
    }
    let mut batch = Vec::new();
    let mut multi = HashSet::new();
    let mut none = 0usize;
    for &pid in &c.ids {
        match per_photo.get(&pid).map(|v| v.as_slice()) {
            Some([one]) => batch.push(*one),
            Some(v) if v.len() > 1 => {
                multi.insert(pid);
            }
            _ => none += 1,
        }
    }
    log::debug!("grid menu: quick assign {} one-face, {} multi, {none} none", batch.len(), multi.len());
    let select_multi = {
        let grid = c.grid.clone();
        let multi = multi.clone();
        move |cx: &mut App| {
            if let Some(g) = grid.upgrade() {
                g.update(cx, |g, cx| g.select_ids(&multi, cx));
            }
        }
    };
    if batch.is_empty() {
        c.status(format!("No photo with exactly one face. {} with more than one face, {none} with no face.", multi.len()), cx);
        select_multi(cx);
        return;
    }
    let n = batch.len();
    let kind = if style { "character" } else { "person" };
    let me = c.clone();
    let on_done = move |_: &mut Window, cx: &mut App| {
        me.status(
            format!(
                "Assigned {n} faces to the {kind}. Skipped {} photos with more than one face and {none} with no face.",
                multi.len()
            ),
            cx,
        );
        me.changed(cx);
        select_multi(cx);
    };
    if style {
        crate::characters::assign_photos_to_character_dialog(c.shared.clone(), batch, n, None, on_done, window, cx);
    } else {
        crate::people::assign_photos_to_person_dialog(c.shared.clone(), batch, n, None, on_done, window, cx);
    }
}
