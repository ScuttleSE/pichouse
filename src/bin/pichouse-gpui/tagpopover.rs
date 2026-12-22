//! The tag popover of a grid cell. It shows in a dialog.
//!
//! It lists the tags of the target photos. With more than one target photo,
//! each tag shows a count ("cat (3/5)"). An unconfirmed AI tag has a confirm
//! button. Each tag has a remove button. The entry at the bottom adds a tag
//! to all target photos.
// TODO: port fill_ptr (the PTR tag list) when the PTR code exists.

use std::sync::Arc;

use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::tags::GroupTag;
use pichouse::db::Library;

use crate::tagentry::{TagEntry, TagEntryEvent};

pub enum TagPopoverEvent {
    Changed,
}

pub struct TagPopover {
    lib: Arc<Library>,
    ids: Vec<i64>,
    tags: Vec<GroupTag>,
    entry: Entity<TagEntry>,
    _sub: Subscription,
}

impl EventEmitter<TagPopoverEvent> for TagPopover {}

impl TagPopover {
    pub fn new(lib: Arc<Library>, ids: Vec<i64>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let entry = cx.new(|cx| TagEntry::new(lib.clone(), "Add a tag…", window, cx));
        let sub = cx.subscribe(&entry, |this, _, ev: &TagEntryEvent, cx| {
            let TagEntryEvent::Submit(names) = ev;
            if let Err(e) = this.lib.add_tags_to_photos(&this.ids, names) {
                log::warn!("add tags failed: {e}");
            }
            this.changed(cx);
        });
        let mut me = TagPopover { lib, ids, tags: Vec::new(), entry, _sub: sub };
        me.reload();
        me
    }

    fn reload(&mut self) {
        self.tags = self.lib.tags_for_photos(&self.ids).unwrap_or_default();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.reload();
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

/// Open the tag dialog for `ids`. The returned entity emits `Changed`
/// after each change.
pub fn show(lib: Arc<Library>, ids: Vec<i64>, window: &mut Window, cx: &mut App) -> Entity<TagPopover> {
    let pop = cx.new(|cx| TagPopover::new(lib, ids, window, cx));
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
                div().text_xs().text_color(rgb(0x888888)).child(format!("Tags of {n} photos")),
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
        div().flex().flex_col().gap_2().py_2().child(list).child(self.entry.clone())
    }
}
