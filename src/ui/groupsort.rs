//! The sort order of the "Unidentified" tiles in the Faces and Characters
//! views. The sort changes only the display order. It does not change a group.

use std::collections::HashMap;

use gpui_kit::component::button::Button;
use gpui_kit::component::Sizable;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::Library;
use pichouse::model::UnnamedGroupInfo;
use pichouse::prefs;

/// One sort order for the unnamed groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupSort {
    MostImages,
    FewestImages,
    Newest,
    Oldest,
    Similar,
}

impl GroupSort {
    /// All the sort orders, in menu order.
    pub const ALL: [GroupSort; 5] = [
        GroupSort::MostImages,
        GroupSort::FewestImages,
        GroupSort::Newest,
        GroupSort::Oldest,
        GroupSort::Similar,
    ];

    /// The text in the sort menu.
    pub fn label(self) -> &'static str {
        match self {
            GroupSort::MostImages => "Most images",
            GroupSort::FewestImages => "Fewest images",
            GroupSort::Newest => "Newest group",
            GroupSort::Oldest => "Oldest group",
            GroupSort::Similar => "Similar together",
        }
    }

    /// The value in the settings table.
    pub fn key(self) -> &'static str {
        match self {
            GroupSort::MostImages => "most",
            GroupSort::FewestImages => "fewest",
            GroupSort::Newest => "newest",
            GroupSort::Oldest => "oldest",
            GroupSort::Similar => "similar",
        }
    }

    /// Read a settings value. An unknown value gives `MostImages`.
    pub fn from_key(s: &str) -> GroupSort {
        GroupSort::ALL
            .into_iter()
            .find(|g| g.key() == s)
            .unwrap_or(GroupSort::MostImages)
    }
}

/// Sort the unnamed groups `(cluster_id, count)` with `info`. The noise
/// group (-1) always stays last. A group with no entry in `info` uses a time
/// of 0 and an empty centroid.
pub fn sort_groups(
    groups: Vec<(i64, i64)>,
    info: &[UnnamedGroupInfo],
    sort: GroupSort,
) -> Vec<(i64, i64)> {
    let by_id: HashMap<i64, &UnnamedGroupInfo> = info.iter().map(|g| (g.cluster_id, g)).collect();
    let newest = |id: i64| by_id.get(&id).map(|g| g.newest).unwrap_or(0);
    let (mut v, noise): (Vec<_>, Vec<_>) = groups.into_iter().partition(|(c, _)| *c != -1);
    // Each sort uses the cluster id as the last key, so the order is stable.
    match sort {
        GroupSort::MostImages => v.sort_by_key(|&(c, n)| (-n, c)),
        GroupSort::FewestImages => v.sort_by_key(|&(c, n)| (n, c)),
        GroupSort::Newest => v.sort_by_key(|&(c, _)| (-newest(c), c)),
        GroupSort::Oldest => v.sort_by_key(|&(c, _)| (newest(c), c)),
        GroupSort::Similar => {
            v.sort_by_key(|&(c, n)| (-n, c));
            let cents: Vec<Vec<f32>> = v
                .iter()
                .map(|(c, _)| by_id.get(c).map(|g| g.centroid.clone()).unwrap_or_default())
                .collect();
            let order = order_by_similarity(&cents);
            v = order.into_iter().map(|i| v[i]).collect();
        }
    }
    v.extend(noise);
    v
}

/// Order the items so that similar centroids are next to each other. The
/// chain starts at index 0. Each next item is the unused item nearest to the
/// current item (cosine similarity). An item with an empty centroid goes to
/// the end, in its original order. The result is a permutation of the indices.
pub fn order_by_similarity(centroids: &[Vec<f32>]) -> Vec<usize> {
    let unit: Vec<Option<Vec<f32>>> = centroids
        .iter()
        .map(|c| {
            let n = c.iter().map(|x| x * x).sum::<f32>().sqrt();
            (n > 0.0).then(|| c.iter().map(|x| x / n).collect())
        })
        .collect();
    let mut left: Vec<usize> = (0..unit.len()).filter(|&i| unit[i].is_some()).collect();
    let mut out = Vec::with_capacity(unit.len());
    if !left.is_empty() {
        let mut cur = left.remove(0);
        out.push(cur);
        while !left.is_empty() {
            let a = unit[cur].as_ref().unwrap();
            let mut best = 0;
            let mut best_sim = f32::NEG_INFINITY;
            for (k, &j) in left.iter().enumerate() {
                let b = unit[j].as_ref().unwrap();
                let sim = if a.len() == b.len() {
                    a.iter().zip(b).map(|(x, y)| x * y).sum()
                } else {
                    -2.0
                };
                if sim > best_sim {
                    best_sim = sim;
                    best = k;
                }
            }
            cur = left.remove(best);
            out.push(cur);
        }
    }
    out.extend((0..unit.len()).filter(|&i| unit[i].is_none()));
    out
}

/// The sort setting key of the Faces view.
pub const FACES_SORT_KEY: &str = prefs::KEY_FACES_UNNAMED_SORT;
/// The sort setting key of the Characters view.
pub const CHARS_SORT_KEY: &str = prefs::KEY_CHARS_UNNAMED_SORT;

/// Read a saved sort. A missing or unknown value gives `MostImages`.
pub fn load_sort(lib: &Library, key: &str) -> GroupSort {
    GroupSort::from_key(&lib.get_setting(key, "most").unwrap_or_default())
}

pub fn save_sort(lib: &Library, key: &str, sort: GroupSort) {
    let _ = lib.set_setting(key, sort.key());
}

/// Read a collapsed flag. The default is expanded.
pub fn load_collapsed(lib: &Library, key: &str) -> bool {
    lib.get_setting(key, "0").map(|v| v == "1").unwrap_or(false)
}

pub fn save_collapsed(lib: &Library, key: &str, collapsed: bool) {
    let _ = lib.set_setting(key, if collapsed { "1" } else { "0" });
}

/// Render a collapsible section header: a line, an arrow, a title with a
/// count, and an optional trailing element. Return `None` when the header
/// must hide (`n` is 0 or `show_header` is false). `on_toggle` gets the new
/// collapsed state. The caller shows the content only when
/// `section_visible` is true.
pub fn section_header(
    id: impl Into<ElementId>,
    name: &str,
    n: usize,
    show_header: bool,
    collapsed: bool,
    trailing: Option<AnyElement>,
    on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Option<Div> {
    if !show_header || n == 0 {
        return None;
    }
    let row = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .id("section-toggle")
                .flex()
                .flex_row()
                .flex_1()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(move |_, window, cx| on_toggle(!collapsed, window, cx))
                .child(
                    div()
                        .w(px(16.0))
                        .text_color(rgb(0x888888))
                        .child(if collapsed { "▸" } else { "▾" }),
                )
                .child(
                    div()
                        .text_color(rgb(0xdddddd))
                        .font_weight(FontWeight::BOLD)
                        .child(format!("{name} ({n})")),
                ),
        )
        .children(trailing);
    Some(
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .mt_2()
            .mx_2()
            .child(div().h(px(1.0)).w_full().bg(rgb(0x303036)))
            .child(row),
    )
}

/// True when the section content must show. Without a header the content
/// never collapses.
pub fn section_visible(n: usize, show_header: bool, collapsed: bool) -> bool {
    n > 0 && (!show_header || !collapsed)
}

/// The "Sort:" label and a drop-down button with the five sort orders.
/// Use it as the `trailing` element of the "Unidentified" header.
pub fn sort_menu(
    current: GroupSort,
    on_select: impl Fn(GroupSort, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_select = std::rc::Rc::new(on_select);
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .child(div().text_color(rgb(0x888888)).child("Sort:"))
        .child(
            Button::new("unnamed-sort")
                .small()
                .outline()
                .label(format!("{} ▾", current.label()))
                .dropdown_menu(move |mut menu, _, _| {
                    for s in GroupSort::ALL {
                        let cb = on_select.clone();
                        let mark = if s == current { "✓ " } else { "    " };
                        menu = menu.item(
                            PopupMenuItem::new(format!("{mark}{}", s.label()))
                                .on_click(move |_, window, cx| cb(s, window, cx)),
                        );
                    }
                    menu
                }),
        )
        .into_any_element()
}

/// A wrapping tile container. Tiles keep an 8 px gap.
pub fn tile_flow() -> Div {
    div().flex().flex_row().flex_wrap().gap_2().p_2().items_start()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: i64, newest: i64, c: Vec<f32>) -> UnnamedGroupInfo {
        UnnamedGroupInfo { cluster_id: id, newest, centroid: c }
    }

    #[::core::prelude::v1::test]
    fn similar_groups_sit_together() {
        // A and C are similar. B is different.
        let c = vec![vec![1.0, 0.0], vec![0.0, 1.0], vec![0.9, 0.1]];
        assert_eq!(order_by_similarity(&c), vec![0, 2, 1]);
    }

    #[::core::prelude::v1::test]
    fn empty_centroid_goes_last() {
        let c = vec![vec![], vec![1.0, 0.0], vec![0.0, 1.0]];
        assert_eq!(order_by_similarity(&c), vec![1, 2, 0]);
    }

    #[::core::prelude::v1::test]
    fn sorts_and_keeps_noise_last() {
        let groups = vec![(-1, 9), (1, 2), (2, 5), (3, 3)];
        let inf = vec![
            info(1, 30, vec![1.0, 0.0]),
            info(2, 10, vec![0.0, 1.0]),
            info(3, 20, vec![0.1, 0.9]),
        ];
        let ids = |s| {
            sort_groups(groups.clone(), &inf, s)
                .into_iter()
                .map(|(c, _)| c)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(GroupSort::MostImages), vec![2, 3, 1, -1]);
        assert_eq!(ids(GroupSort::FewestImages), vec![1, 3, 2, -1]);
        assert_eq!(ids(GroupSort::Newest), vec![1, 3, 2, -1]);
        assert_eq!(ids(GroupSort::Oldest), vec![2, 3, 1, -1]);
        assert_eq!(ids(GroupSort::Similar), vec![2, 3, 1, -1]);
    }

    #[::core::prelude::v1::test]
    fn key_round_trip() {
        for s in GroupSort::ALL {
            assert_eq!(GroupSort::from_key(s.key()), s);
        }
        assert_eq!(GroupSort::from_key("x"), GroupSort::MostImages);
    }
}
