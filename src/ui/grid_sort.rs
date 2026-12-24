//! Photo order for the grid and the Thumbnails settings pane.
use crate::grid::Source;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::{db::Library, model::Photo, prefs::KEY_SORT_ORDER};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Name,
    Folder,
    Taken,
    Added,
    Modified,
    Size,
    Resolution,
    Faces,
}

use self::Field::{Added, Faces, Folder, Modified, Name, Resolution, Size, Taken};

// Each row gives the label and the two stored values. Keep the GTK values.
const FIELDS: [(Field, &str, &str, &str); 8] = [
    (Name, "Filename", "name_asc", "name_desc"),
    (Folder, "Folder", "folder_asc", "folder_desc"),
    (Taken, "Date taken", "date_asc", "date"),
    (Added, "Date added", "added_asc", "added_desc"),
    (Modified, "Date modified", "modified_asc", "modified_desc"),
    (Size, "File size", "size_asc", "size_desc"),
    (
        Resolution,
        "Resolution",
        "resolution_asc",
        "resolution_desc",
    ),
    (
        Faces,
        "Unassigned faces",
        "unassigned_first",
        "unassigned_last",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Order {
    field: Field,
    descending: bool,
}

pub fn key(source: &Source) -> Option<String> {
    let (kind, id) = match source {
        Source::Folder(id) => ("folder", id),
        Source::Person(id) => ("person", id),
        Source::Character(id) => ("character", id),
        Source::VirtualAlbum(id) => ("virtual", id),
        Source::SquashedAlbum(id) => ("album", id),
        // Regrouping can change cluster IDs. Keep one order for each kind.
        Source::Cluster(_) => return Some(format!("{KEY_SORT_ORDER}.unidentified.people")),
        Source::StyleCluster(_) => {
            return Some(format!("{KEY_SORT_ORDER}.unidentified.characters"))
        }
        _ => return None,
    };
    Some(format!("{KEY_SORT_ORDER}.{kind}.{id}"))
}

fn parse(value: &str) -> Option<Order> {
    let value = if value == "filename" {
        "name_asc"
    } else {
        value
    };
    FIELDS.iter().find_map(|&(field, _, asc, desc)| {
        (value == asc || value == desc).then_some(Order {
            field,
            descending: value == desc,
        })
    })
}

pub fn value(order: Option<Order>) -> &'static str {
    let Some(order) = order else { return "" };
    let (_, _, asc, desc) = FIELDS[order.field as usize];
    if order.descending {
        desc
    } else {
        asc
    }
}

pub fn global(lib: &Library) -> Option<Order> {
    parse(&lib.get_setting(KEY_SORT_ORDER, "").unwrap_or_default())
}

#[derive(Clone, Copy, Default)]
pub struct Preference {
    pub order: Option<Order>,
    pub inherited: bool,
}

impl Preference {
    pub fn load(lib: &Library, source: &Source) -> Self {
        let local_key = key(source);
        if local_key.is_none() && !matches!(source, Source::Ignored(_)) {
            return Self::default();
        }
        let local = local_key.and_then(|k| parse(&lib.get_setting(&k, "").unwrap_or_default()));
        Self {
            order: local.or_else(|| global(lib)),
            inherited: local.is_none(),
        }
    }

    pub fn apply(self, lib: &Library, photos: &mut [Photo], ids: &[i64]) {
        let Some(order) = self.order else { return };
        let unassigned = if order.field == Faces {
            lib.photos_with_unassigned_faces(ids).unwrap_or_else(|e| {
                log::warn!("Cannot read unassigned faces: {e}");
                HashSet::new()
            })
        } else {
            HashSet::new()
        };
        order.sort(photos, &unassigned);
    }
}

impl Order {
    fn sort(self, photos: &mut [Photo], unassigned: &HashSet<i64>) {
        let pixels = |p: &Photo| i64::from(p.width) * i64::from(p.height);
        photos.sort_by(|a, b| {
            let primary = match self.field {
                Name => a.filename.cmp(&b.filename),
                Folder => Path::new(&a.path)
                    .parent()
                    .cmp(&Path::new(&b.path).parent()),
                Taken => a.taken_at.cmp(&b.taken_at),
                Added => a.added_at.cmp(&b.added_at),
                Modified => a.mod_time.cmp(&b.mod_time),
                Size => a.size.cmp(&b.size),
                Resolution => pixels(a).cmp(&pixels(b)),
                Faces => unassigned.contains(&b.id).cmp(&unassigned.contains(&a.id)),
            };
            let primary = if self.descending {
                primary.reverse()
            } else {
                primary
            };
            primary
                .then_with(|| {
                    if self.field == Faces {
                        b.taken_at.cmp(&a.taken_at)
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.filename.cmp(&b.filename))
                .then_with(|| a.id.cmp(&b.id))
        });
    }
}

pub fn controls<T: 'static>(
    cx: &mut Context<T>,
    pref: Preference,
    settings: bool,
    change: impl Fn(&mut T, Option<Order>, &mut Context<T>) + Clone + 'static,
) -> Div {
    let me = cx.entity().downgrade();
    let select = change.clone();
    let label = pref
        .order
        .map_or("Original order", |o| FIELDS[o.field as usize].1);
    let reset = if settings {
        "Original order"
    } else {
        "Use global default"
    };
    let menu = Button::new("grid-sort")
        .label(format!("Sort by: {label}"))
        .dropdown_menu(move |mut menu, _, _| {
            let item = |label: &'static str, order: Option<Order>, checked: bool| {
                let me = me.clone();
                let select = select.clone();
                PopupMenuItem::new(label)
                    .checked(checked)
                    .on_click(move |_, _, cx| {
                        let _ = me.update(cx, |this, cx| select(this, order, cx));
                    })
            };
            for (field, label, _, _) in FIELDS {
                let active = pref.order.filter(|o| o.field == field);
                let order = active.unwrap_or(Order {
                    field,
                    descending: matches!(field, Taken | Added | Modified | Size | Resolution),
                });
                menu = menu.item(item(label, Some(order), active.is_some()));
            }
            menu.separator().item(item(reset, None, pref.inherited))
        });
    let mut row = div().flex().items_center().gap_1().child(menu);
    if let Some(mut order) = pref.order {
        let label = match (order.field, order.descending) {
            (Faces, false) => "First",
            (Faces, true) => "Last",
            (_, false) => "↑",
            (_, true) => "↓",
        };
        order.descending = !order.descending;
        row = row.child(
            Button::new("grid-direction")
                .label(label)
                .on_click(cx.listener(move |this, _, _, cx| change(this, Some(order), cx))),
        );
    }
    row
}

#[cfg(test)]
mod tests {
    use super::{
        key, parse, value, HashSet, Library, Modified, Name, Photo, Preference, Resolution, Source,
        Taken, FIELDS, KEY_SORT_ORDER,
    };

    #[test]
    fn individual_orders_survive_a_restart_and_reset_to_the_current_default() {
        let path =
            std::env::temp_dir().join(format!("pichouse-grid-sort-{}.db", std::process::id()));
        let views = [
            Source::Folder(1),
            Source::Person(1),
            Source::Character(1),
            Source::VirtualAlbum(1),
            Source::SquashedAlbum(1),
            Source::Cluster(1),
            Source::StyleCluster(1),
        ];
        let lib = Library::open_at(&path).unwrap();
        assert_eq!(Preference::load(&lib, &views[0]).order, None);
        for (source, &(_, _, asc, _)) in views.iter().zip(&FIELDS) {
            lib.set_setting(&key(source).unwrap(), asc).unwrap();
        }
        drop(lib);
        let lib = Library::open_at(&path).unwrap();
        lib.set_setting(KEY_SORT_ORDER, "date").unwrap();
        assert_eq!(key(&Source::Cluster(42)), key(&Source::Cluster(1)));
        assert_eq!(
            key(&Source::StyleCluster(42)),
            key(&Source::StyleCluster(1))
        );
        for (source, &(_, _, asc, _)) in views.iter().zip(&FIELDS) {
            let pref = Preference::load(&lib, source);
            assert!(!pref.inherited);
            assert_eq!(value(pref.order), asc);
            lib.set_setting(&key(source).unwrap(), value(None)).unwrap();
            assert_eq!(Preference::load(&lib, source).order, parse("date"));
        }
        for source in [
            Source::Folder(2),
            Source::Cluster(1),
            Source::StyleCluster(1),
        ] {
            assert!(Preference::load(&lib, &source).inherited);
            assert_eq!(Preference::load(&lib, &source).order, parse("date"));
        }
        assert_eq!(Preference::load(&lib, &Source::NewFiles).order, None);
        drop(lib);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn each_field_sorts_in_both_directions() {
        assert_eq!(parse("filename"), parse("name_asc"));
        assert_eq!(parse("unknown"), None);
        let mut photos = [
            Photo {
                id: 1,
                filename: "a".into(),
                path: "/z/a".into(),
                taken_at: 1,
                added_at: 2,
                mod_time: 1,
                size: 2,
                width: 10,
                height: 1,
                ..Default::default()
            },
            Photo {
                id: 2,
                filename: "b".into(),
                path: "/a/b".into(),
                taken_at: 2,
                added_at: 1,
                mod_time: 2,
                size: 1,
                width: 4,
                height: 4,
                ..Default::default()
            },
        ];
        let faces = HashSet::from([2]);
        for (field, _, asc, desc) in FIELDS {
            let first = if matches!(field, Name | Taken | Modified | Resolution) {
                1
            } else {
                2
            };
            for (code, expected) in [(asc, first), (desc, 3 - first)] {
                let order = parse(code).unwrap();
                assert_eq!(value(Some(order)), code);
                order.sort(&mut photos, &faces);
                assert_eq!(photos[0].id, expected, "{code}");
            }
        }
    }
}
