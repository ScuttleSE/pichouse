//! The tag popover of a grid cell. It shows in a dialog.
//!
//! It lists the tags of the target photos. With more than one target photo,
//! each tag shows a count ("cat (3/5)"). An unconfirmed AI tag has a confirm
//! button. Each tag has a remove button. The entry at the bottom adds a tag
//! to all target photos.
//! A PTR section lists the PTR tags that the photos do not have yet.

use std::sync::Arc;

use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::tags::GroupTag;
use pichouse::db::Library;
use pichouse::model::Photo;

use crate::tagentry::{TagEntry, TagEntryEvent};

pub enum TagPopoverEvent {
    Changed,
}

pub struct Targets {
    ids: Vec<i64>,
    ptr_ids: Vec<i64>,
}

impl Targets {
    pub fn new<'a>(items: impl IntoIterator<Item = &'a Photo>) -> Self {
        let mut ids = Vec::new();
        let mut ptr_ids = Vec::new();
        for p in items {
            ids.push(p.id);
            if !p.is_video && !p.hash.is_empty() {
                ptr_ids.push(p.id);
            }
        }
        Self { ids, ptr_ids }
    }
}

#[cfg(test)]
mod tests {
    use super::{Photo, Targets};

    #[test]
    fn manual_tags_include_files_without_image_hashes() {
        let items = [
            Photo { id: 1, is_video: true, ..Default::default() },
            Photo { id: 2, hash: "abc".into(), ..Default::default() },
            Photo { id: 3, ..Default::default() },
        ];
        let targets = Targets::new(&items);
        assert_eq!(targets.ids, [1, 2, 3]);
        assert_eq!(targets.ptr_ids, [2]);
        assert!(Targets::new(&items[..1]).ptr_ids.is_empty());
        assert_eq!(Targets::new(&items[1..2]).ptr_ids, [2]);
    }
}

pub struct TagPopover {
    lib: Arc<Library>,
    ids: Vec<i64>,
    ptr_ids: Vec<i64>,
    tags: Vec<GroupTag>,
    revision: u64,
    entry: Entity<TagEntry>,
    /// PTR tag name to the target photos with it. None when the PTR is off.
    ptr: Option<Vec<(String, Vec<i64>)>>,
    _sub: Subscription,
}

impl EventEmitter<TagPopoverEvent> for TagPopover {}

impl TagPopover {
    fn new(lib: Arc<Library>, targets: Targets, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let entry = cx.new(|cx| TagEntry::new(lib.clone(), "Add a tag…", window, cx));
        let sub = cx.subscribe(&entry, |this, _, ev: &TagEntryEvent, cx| {
            let TagEntryEvent::Submit(names) = ev;
            if let Err(e) = this.lib.add_tags_to_photos(&this.ids, names) {
                log::warn!("add tags failed: {e}");
            }
            this.changed(cx);
        });
        let Targets { ids, ptr_ids } = targets;
        let mut me = TagPopover { lib, ids, ptr_ids, tags: Vec::new(), revision: 0, entry, ptr: None, _sub: sub };
        me.reload(cx);
        me
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.tags = self.lib.tags_for_photos(&self.ids).unwrap_or_default();
        if self.ptr_ids.is_empty() { return; }
        self.ptr = None;
        self.revision += 1;
        let revision = self.revision;
        let lib = self.lib.clone();
        let ids = self.ptr_ids.clone();
        let work = cx.background_executor().spawn(async move {
            let map = crate::ptrjobs::lookup(&lib, &ids)?;
            let mut by_tag: std::collections::BTreeMap<String, Vec<i64>> = Default::default();
            for (id, tags) in map {
                if tags.is_empty() { continue; }
                let existing = lib.photo_tags(id).ok()?;
                for t in tags {
                    if !existing.iter().any(|tag| tag.name == t) {
                        by_tag.entry(t).or_default().push(id);
                    }
                }
            }
            Some(by_tag.into_iter().collect::<Vec<_>>())
        });
        cx.spawn(async move |this, cx| {
            let Some(ptr) = work.await else { return };
            let _ = this.update(cx, |this, cx| {
                if this.revision == revision {
                    this.ptr = Some(ptr);
                    cx.notify();
                }
            });
        }).detach();
    }

    /// Add PTR tags as user tags.
    fn add_ptr(&mut self, items: Vec<(String, Vec<i64>)>, cx: &mut Context<Self>) {
        for (name, pids) in items {
            for id in pids {
                let _ = self.lib.add_photo_tags(id, &[name.clone()], pichouse::model::TagSource::User);
            }
        }
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.reload(cx);
        cx.emit(TagPopoverEvent::Changed);
        cx.notify();
    }

    fn remove(&mut self, name: &str, cx: &mut Context<Self>) {
        let _ = self.lib.remove_tag_from_photos(&self.ids, name);
        self.changed(cx);
    }

    fn confirm(&mut self, name: &str, cx: &mut Context<Self>) {
        let _ = self.lib.confirm_tag_on_photos(&self.ids, name);
        self.changed(cx);
    }
}

/// Open the tag dialog for the selection. The returned entity emits `Changed`
/// after each change.
pub fn show(lib: Arc<Library>, targets: Targets, window: &mut Window, cx: &mut App) -> Entity<TagPopover> {
    let pop = cx.new(|cx| TagPopover::new(lib, targets, window, cx));
    let entry = pop.read(cx).entry.clone();
    let input = entry.read(cx).input.clone();
    input.focus_handle(cx).focus(window, cx);
    let view = pop.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Tags")
            .w(px(360.0))
            .child(view.clone())
    });
    pop
}

impl Render for TagPopover {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.ids.len();
        let mut list = div().flex().flex_col().gap_1().max_h(px(300.0)).overflow_y_hidden();
        if n > 1 {
            list = list.child(
                div().text_xs().text_color(rgb(0x888888)).child(format!("Tags for {n} files")),
            );
        }
        if self.tags.is_empty() {
            list = list.child(div().text_sm().text_color(rgb(0x888888)).child("No tags yet."));
        }
        for (i, t) in self.tags.iter().enumerate() {
            let label = if n > 1 { format!("{} ({}/{n})", t.name, t.count) } else { t.name.clone() };
            let mut row = div().flex().flex_row().items_center().gap_1().text_sm();
            row = row.child(div().flex_1().text_color(if t.ai_only { rgb(0x6a8fc0) } else { rgb(0xdddddd) }).child(label));
            if t.ai_only {
                let nm = t.name.clone();
                row = row.child(
                    div()
                        .id(("confirm", i))
                        .px_1()
                        .cursor_pointer()
                        .text_color(rgb(0x6a8fc0))
                        .hover(|d| d.bg(rgb(0x2c2c33)))
                        .on_click(cx.listener(move |this, _, _, cx| this.confirm(&nm, cx)))
                        .child("✓"),
                );
            }
            let nm = t.name.clone();
            row = row.child(
                div()
                    .id(("remove", i))
                    .px_1()
                    .cursor_pointer()
                    .text_color(rgb(0x888888))
                    .hover(|d| d.bg(rgb(0x2c2c33)))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(&nm, cx)))
                    .child("×"),
            );
            list = list.child(row);
        }
        let mut out = div().flex().flex_col().gap_2().py_2().child(list).child(self.entry.clone());
        if let Some(ptr) = &self.ptr {
            let n = self.ptr_ids.len();
            let all = ptr.clone();
            let mut sec = div().flex().flex_col().gap_1().max_h(px(200.0)).id("ptr-list").overflow_y_scroll();
            let mut head = div()
                .flex()
                .flex_row()
                .items_center()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(div().flex_1().child(format!("PTR tags ({})", ptr.len())));
            if ptr.is_empty() {
                head = head.child(div().text_xs().text_color(rgb(0x888888)).child("No PTR tags to add."));
            } else {
                head = head.child(
                    div()
                        .id("ptr-all")
                        .px_1()
                        .cursor_pointer()
                        .text_xs()
                        .hover(|d| d.bg(rgb(0x2c2c33)))
                        .on_click(cx.listener(move |this, _, _, cx| this.add_ptr(all.clone(), cx)))
                        .child("Add all"),
                );
            }
            for (i, (name, pids)) in ptr.iter().enumerate() {
                let text = if n == 1 { name.clone() } else { format!("{name} ({}/{n})", pids.len()) };
                let item = vec![(name.clone(), pids.clone())];
                sec = sec.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .text_sm()
                        .child(div().flex_1().text_color(rgb(0xb08a5a)).child(text))
                        .child(
                            div()
                                .id(("ptr-add", i))
                                .px_1()
                                .cursor_pointer()
                                .hover(|d| d.bg(rgb(0x2c2c33)))
                                .on_click(cx.listener(move |this, _, _, cx| this.add_ptr(item.clone(), cx)))
                                .child("+"),
                        ),
                );
            }
            out = out.child(head).child(sec);
        }
        out
    }
}
