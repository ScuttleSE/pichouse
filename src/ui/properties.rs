//! The right-hand properties panel with "Pic Info", "Tags", "Edit", and
//! (for a matched video) "Scene" tabs.

#![allow(dead_code)]

use std::sync::Arc;

use crate::tagentry::{TagEntry, TagEntryEvent};
use gpui_kit::component::{clipboard::Clipboard, label::Label};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::tags::GroupTag;
use pichouse::db::StashMatch;
use pichouse::model::Photo;

use crate::Shared;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Info,
    Tags,
    Edit,
    Scene,
}

pub enum PropertiesEvent {
    TagsChanged,
}

fn first_image(photos: &[Photo]) -> Option<usize> {
    photos.iter().position(|p| !p.is_video)
}

#[cfg(test)]
mod tests {
    use super::{first_image, Photo};

    #[test]
    fn selected_image_skips_videos_in_view_order() {
        let items = [
            Photo { id: 1, is_video: true, ..Default::default() },
            Photo { id: 2, ..Default::default() },
            Photo { id: 3, ..Default::default() },
        ];
        assert!(first_image(&items[..1]).is_none());
        assert_eq!(first_image(&items), Some(1));
        assert_eq!(first_image(&items[1..]), Some(0));
    }
}

pub struct Properties {
    shared: Arc<Shared>,
    photos: Vec<Photo>,
    problems: Vec<String>,
    image_index: Option<usize>,
    tags: Vec<GroupTag>,
    stash_match: Option<StashMatch>,
    stash_fingerprint: Option<u64>,
    stash_lookup: Option<(String, i64)>,
    fans_lookup: Option<(String, i64)>,
    tab: Tab,
    input: Entity<TagEntry>,
    pub editor: Entity<crate::editor::EditPanel>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<PropertiesEvent> for Properties {}

impl Properties {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lib = shared.lib.clone();
        let input = cx.new(|cx| TagEntry::new(lib, "Add a tag…", window, cx));
        let sub = cx.subscribe(&input, |this, _, ev: &TagEntryEvent, cx| {
            let TagEntryEvent::Submit(names) = ev;
            this.add(names, cx);
        });
        let editor = cx.new(|cx| crate::editor::EditPanel::new(shared.clone(), window, cx));
        Properties {
            editor,
            shared,
            photos: Vec::new(),
            problems: Vec::new(),
            image_index: None,
            tags: Vec::new(),
            stash_match: None,
            stash_fingerprint: None,
            stash_lookup: None,
            fans_lookup: None,
            tab: Tab::Info,
            input,
            _subs: vec![sub],
        }
    }

    pub fn set_photos(&mut self, photos: Vec<Photo>, window: &mut Window, cx: &mut Context<Self>) {
        let one = (photos.len() == 1 && photos[0].id != 0).then(|| photos[0].clone());
        self.editor.update(cx, |e, cx| e.set_photo(one, window, cx));
        self.image_index = first_image(&photos);
        self.photos = photos;
        self.refresh_problems(cx);
        self.reload_tags();
        self.reload_stash_match();
        cx.notify();
    }

    fn reload_stash_match(&mut self) {
        self.fans_lookup = match self.photos.as_slice() {
            [p] if p.is_video && p.id > 0 => self.shared.lib.lookup_for(pichouse::stashbox::Provider::FansDb, p.id).ok().flatten(),
            _ => None,
        };
        self.stash_lookup = match self.photos.as_slice() {
            [p] if p.is_video && p.id > 0 => self.shared.lib.stash_lookup(p.id).ok().flatten(),
            _ => None,
        };
        self.stash_fingerprint = match self.photos.as_slice() {
            [p] if p.is_video && p.id > 0 => self.shared.lib.cached_stash_phash(p.id).ok().flatten(),
            _ => None,
        };
        self.stash_match = match self.photos.as_slice() {
            [p] if p.is_video && p.id != 0 => self.shared.lib.stash_match(p.id).ok().flatten(),
            _ => None,
        };
    }

    pub fn refresh_problems(&mut self, cx: &mut Context<Self>) {
        self.problems = match self.photos.as_slice() {
            [p] if p.id > 0 => self.shared.lib.problem_details(p.id).unwrap_or_default(),
            _ => Vec::new(),
        };
        cx.notify();
    }

    pub fn selected_image(&self) -> Option<&Photo> {
        self.image_index.map(|i| &self.photos[i])
    }

    pub fn refresh_tags(&mut self, cx: &mut Context<Self>) {
        self.reload_tags();
        cx.notify();
    }

    /// Re-read the selected video's Stash match. Call after a Stash import
    /// job finishes, so an already-open properties panel picks it up.
    pub fn refresh_stash_match(&mut self, cx: &mut Context<Self>) {
        self.reload_stash_match();
        cx.notify();
    }

    fn ids(&self) -> Vec<i64> {
        self.photos.iter().map(|p| p.id).filter(|id| *id != 0).collect()
    }

    fn reload_tags(&mut self) {
        let ids = self.ids();
        self.tags = if ids.is_empty() {
            Vec::new()
        } else {
            self.shared.lib.tags_for_photos(&ids).unwrap_or_default()
        };
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.reload_tags();
        cx.emit(PropertiesEvent::TagsChanged);
        cx.notify();
    }

    fn add(&mut self, names: &[String], cx: &mut Context<Self>) {
        let ids = self.ids();
        if names.is_empty() || ids.is_empty() {
            return;
        }
        if let Err(e) = self.shared.lib.add_tags_to_photos(&ids, names) {
            log::warn!("add tags failed: {e}");
            return;
        }
        self.changed(cx);
    }

    fn remove(&mut self, name: &str, cx: &mut Context<Self>) {
        let ids = self.ids();
        if let Err(e) = self.shared.lib.remove_tag_from_photos(&ids, name) {
            log::warn!("remove tag failed: {e}");
            return;
        }
        self.changed(cx);
    }

    fn confirm(&mut self, name: &str, cx: &mut Context<Self>) {
        let ids = self.ids();
        if let Err(e) = self.shared.lib.confirm_tag_on_photos(&ids, name) {
            log::warn!("confirm tag failed: {e}");
            return;
        }
        self.changed(cx);
    }

    fn tab_button(&self, label: &'static str, tab: Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active_tab() == tab;
        div()
            .id(label)
            .flex_1()
            .py_1()
            .text_center()
            .text_sm()
            .cursor_pointer()
            .text_color(if active { rgb(0xffffff) } else { rgb(0x888888) })
            .border_b_2()
            .border_color(if active { rgb(0x4a7fd0) } else { rgb(0x1c1c1f) })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.tab = tab;
                cx.notify();
            }))
            .child(label)
    }

    fn video_only(&self) -> bool {
        !self.photos.is_empty() && self.image_index.is_none()
    }

    fn active_tab(&self) -> Tab {
        if self.tab == Tab::Edit && self.video_only() {
            Tab::Info
        } else if self.tab == Tab::Scene && self.stash_match.is_none() {
            Tab::Info
        } else {
            self.tab
        }
    }

    fn info_view(&self) -> Div {
        let col = div().flex().flex_col().gap_2().p_2().text_sm();
        let photos = &self.photos;
        match photos.len() {
            0 => col.text_color(rgb(0x888888)).child("No photo selected."),
            1 => {
                let p = &photos[0];
                let dir = std::path::Path::new(&p.path)
                    .parent()
                    .map(|d| d.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dims = if p.width > 0 && p.height > 0 {
                    format!("{} x {}", p.width, p.height)
                } else {
                    "—".to_string()
                };
                col.child(field("File Name", p.filename.clone()))
                    .when(p.is_video && p.id > 0, |d| d.child(field("Stash fingerprint",
                        self.stash_fingerprint.map(|h| format!("{h:x}")).unwrap_or_else(|| "None".into())
                    )))
                    .when(p.is_video && p.id > 0, |d| {
                        let value = match &self.stash_lookup {
                            Some((status, at)) => format!("{status}\n{} UTC", format_unix(*at)),
                            None => "No lookup recorded".into(),
                        };
                        let fans = match &self.fans_lookup {
                            Some((status, at)) => format!("{status}\n{} UTC", format_unix(*at)),
                            None => "No lookup recorded".into(),
                        };
                        d.child(field("Last StashDB lookup", value)).child(field("Last FansDB lookup", fans))
                    })
                    .when(!self.problems.is_empty(), |d| d.child(field("Problems", self.problems.join("\n"))))
                    .child(field("Location", dir))
                    .child(field("Dimensions", dims))
                    .child(field("File Size", human_size(p.size)))
                    .child(field("Date Taken", format_unix(p.taken_at)))
                    .child(field("File Date", format_unix(p.mod_time)))
            }
            n => {
                let total: i64 = photos.iter().map(|p| p.size).sum();
                let dates: Vec<i64> = photos
                    .iter()
                    .map(|p| if p.taken_at > 0 { p.taken_at } else { p.mod_time })
                    .filter(|d| *d > 0)
                    .collect();
                let range = match (dates.iter().min(), dates.iter().max()) {
                    (Some(a), Some(b)) => format!("{} to {}", format_unix(*a), format_unix(*b)),
                    _ => "—".to_string(),
                };
                let unit = if photos.iter().any(|p| p.is_video) { "files" } else { "photos" };
                col.child(field("Selection", format!("{n} {unit}")))
                    .child(field("Total Size", human_size(total)))
                    .child(field("Date Range", range))
            }
        }
    }

    fn tags_view(&self, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col().gap_1().px_2();
        let n = self.ids().len();
        if self.tags.is_empty() {
            list = list.text_sm().text_color(rgb(0x888888)).child("No tags yet.");
        }
        for (i, t) in self.tags.iter().enumerate() {
            let name = t.name.clone();
            let label = if n > 1 {
                format!("{} ({}/{})", t.name, t.count, n)
            } else {
                t.name.clone()
            };
            let mut row = div().flex().flex_row().items_center().gap_1().text_sm();
            row = row.child(div().w(px(14.0)).text_color(rgb(0x888888)).child(
                if t.ai_only { "◆" } else { "•" },
            ));
            row = row.child(
                Label::new(label)
                    .id(("property-tag", i))
                    .selectable(true)
                    .flex_1()
                    .text_color(if t.ai_only { rgb(0x6fa0e8) } else { rgb(0xdddddd) }),
            );
            if t.ai_only {
                let nm = name.clone();
                row = row.child(
                    div()
                        .id(("confirm", i))
                        .px_1()
                        .cursor_pointer()
                        .text_color(rgb(0x6fa0e8))
                        .hover(|d| d.bg(rgb(0x2c2c33)))
                        .on_click(cx.listener(move |this, _, _, cx| this.confirm(&nm, cx)))
                        .child("✓"),
                );
            }
            row = row.child(
                div()
                    .id(("remove", i))
                    .px_1()
                    .cursor_pointer()
                    .text_color(rgb(0x888888))
                    .hover(|d| d.bg(rgb(0x2c2c33)))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(&name, cx)))
                    .child("×"),
            );
            list = list.child(row);
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .child(self.input.clone())
            .child(list)
    }

    /// The matched Stash scene's metadata, read-only. Never merged into
    /// pichouse's own tags or People: see `src/db/stashdb.rs`.
    fn scene_view(&self) -> Div {
        let col = div().flex().flex_col().gap_2().p_2().text_sm();
        let Some(m) = &self.stash_match else {
            return col.text_color(rgb(0x888888)).child("No Stash match.");
        };
        let source = if m.source == "stash_local" {
            format!("{} via local Stash", m.provider.name())
        } else {
            m.provider.host().to_string()
        };
        col.child(field("Title", m.title.clone().unwrap_or_else(|| "—".into())))
            .child(field("Studio", m.studio.clone().unwrap_or_else(|| "—".into())))
            .child(field("Date", m.release_date.clone().unwrap_or_else(|| "—".into())))
            .child(field(
                "Performers",
                if m.performers.is_empty() { "—".into() } else { m.performers.join(", ") },
            ))
            .child(field("Tags", if m.tags.is_empty() { "—".into() } else { m.tags.join(", ") }))
            .child(field("Source", source.to_string()))
    }
}

impl Render for Properties {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let video_only = self.video_only();
        let body = match self.active_tab() {
            Tab::Info => div().flex_1().min_h_0().child(
                div().id("pic-info-scroll").size_full().overflow_y_scroll().child(self.info_view())),
            Tab::Tags => self.tags_view(cx),
            Tab::Edit => div().flex_1().min_h_0().child(self.editor.clone()),
            Tab::Scene => self.scene_view(),
        };
        let has_stash_match = self.stash_match.is_some();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1c1c1f))
            .text_color(rgb(0xdddddd))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .child(self.tab_button("Pic Info", Tab::Info, cx))
                    .child(self.tab_button("Tags", Tab::Tags, cx))
                    .when(!video_only, |d| d.child(self.tab_button("Edit", Tab::Edit, cx)))
                    .when(has_stash_match, |d| d.child(self.tab_button("Scene", Tab::Scene, cx))),
            )
            .child(body)
    }
}

fn field(caption: &'static str, value: String) -> Div {
    let problems = caption == "Problems";
    let text = SharedString::from(value);
    let action = if problems { "Copy errors".to_string() } else { format!("Copy {caption}") };
    let copy = Clipboard::new(SharedString::from(format!("copy-{caption}")))
        .value(text.clone())
        .tooltip(action.clone())
        .accessibility_label(action);
    div()
        .flex()
        .flex_col()
        .child(
            div().flex().items_center().justify_between()
                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x888888)).child(caption))
                .child(if problems { copy.label("Copy errors") } else { copy }),
        )
        .child(Label::new(text).id(caption).selectable(true)
            .text_color(if problems { rgb(0xffbf80) } else { rgb(0xdddddd) }))
}

pub(crate) fn human_size(n: i64) -> String {
    const UNIT: i64 = 1024;
    if n < UNIT {
        return format!("{n} B");
    }
    let mut div = UNIT;
    let mut exp = 0usize;
    let mut m = n / UNIT;
    while m >= UNIT {
        div *= UNIT;
        exp += 1;
        m /= UNIT;
    }
    let suffix = ['K', 'M', 'G', 'T', 'P', 'E'][exp];
    format!("{:.1} {}B", n as f64 / div as f64, suffix)
}

/// Format a Unix timestamp (UTC) as "YYYY-MM-DD HH:MM:SS".
fn format_unix(unix: i64) -> String {
    if unix <= 0 {
        return "—".to_string();
    }
    let days = unix.div_euclid(86400);
    let s = unix.rem_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}
