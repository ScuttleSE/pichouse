//! Tag Manager dialog: rename, merge, and delete tags globally.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::TagCount;

type Changed = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    List,
    Rename,
    Merge,
    ConfirmDelete,
}

struct TagManager {
    shared: Arc<crate::Shared>,
    tags: Vec<TagCount>,
    selected: Option<String>,
    mode: Mode,
    input: Entity<InputState>,
    error: Option<String>,
    on_changed: Changed,
}

/// Open the tag manager as a dialog in `window`. `on_changed` runs after each change, so the lead can reload the grid tag state and the properties panel.
pub fn open_tag_manager(shared: Arc<crate::Shared>, on_changed: impl Fn(&mut Window, &mut App) + 'static, window: &mut Window, cx: &mut App) {
    let on_changed: Changed = Rc::new(on_changed);
    let view = cx.new(|cx| {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Tag name"));
        cx.subscribe_in(&input, window, |this: &mut TagManager, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.apply(window, cx);
            }
        })
        .detach();
        TagManager { shared, tags: Vec::new(), selected: None, mode: Mode::List, input, error: None, on_changed }
    });
    TagManager::reload(&view, window, cx);
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Tag Manager")
            .w(px(440.0))
            .child(view.clone())
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(Button::new("tm-close").label("Close").on_click(|_, window, cx| window.close_dialog(cx))),
            )
    });
}

impl TagManager {
    /// Read all tags off the UI thread.
    fn reload(view: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let lib = view.read(cx).shared.lib.clone();
        let task = cx.background_executor().spawn(async move { lib.all_tags().unwrap_or_default() });
        let view = view.clone();
        window
            .spawn(cx, async move |cx| {
                let tags = task.await;
                let _ = cx.update(|_, cx| {
                    view.update(cx, |this, cx| {
                        if let Some(s) = &this.selected {
                            if !tags.iter().any(|t| &t.name == s) {
                                this.selected = None;
                            }
                        }
                        this.tags = tags;
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    fn start(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.selected.clone() else { return };
        self.mode = mode;
        self.error = None;
        let text = if mode == Mode::Rename { name } else { String::new() };
        self.input.update(cx, |i, cx| i.set_value(text, window, cx));
        if mode != Mode::ConfirmDelete {
            self.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Run the pending rename, merge, or delete.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.selected.clone() else { return };
        let text = self.input.read(cx).value().trim().to_string();
        let lib = &self.shared.lib;
        let result = match self.mode {
            Mode::List => return,
            Mode::Rename | Mode::Merge if text.is_empty() => return,
            Mode::Rename => lib.rename_tag(&name, &text),
            Mode::Merge => lib.merge_tags(&name, &text),
            Mode::ConfirmDelete => lib.delete_tag(&name),
        };
        match result {
            Ok(()) => {
                self.mode = Mode::List;
                self.error = None;
                self.selected = None;
                cx.notify();
                (self.on_changed)(window, cx);
                let view = cx.entity();
                TagManager::reload(&view, window, cx);
            }
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
            }
        }
    }
}

impl Render for TagManager {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_sel = self.selected.is_some();
        let list = self.tags.iter().enumerate().map(|(i, t)| {
            let sel = self.selected.as_deref() == Some(t.name.as_str());
            let name = t.name.clone();
            div()
                .id(("tm-row", i))
                .flex()
                .flex_row()
                .justify_between()
                .px_2()
                .py_1()
                .text_color(rgb(0xdddddd))
                .bg(if sel { rgb(0x2f4f7f) } else { rgb(0x202024) })
                .hover(|s| s.bg(rgb(0x2c2c33)))
                .cursor_pointer()
                .child(t.name.clone())
                .child(div().text_color(rgb(0x888888)).child(t.count.to_string()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some(name.clone());
                    this.mode = Mode::List;
                    this.error = None;
                    cx.notify();
                }))
        });

        let buttons = div()
            .flex()
            .flex_row()
            .gap_2()
            .child(
                Button::new("tm-rename")
                    .label("Rename…")
                    .disabled(!has_sel)
                    .on_click(cx.listener(|this, _, w, cx| this.start(Mode::Rename, w, cx))),
            )
            .child(
                Button::new("tm-merge")
                    .label("Merge into…")
                    .disabled(!has_sel)
                    .on_click(cx.listener(|this, _, w, cx| this.start(Mode::Merge, w, cx))),
            )
            .child(
                Button::new("tm-delete")
                    .label("Delete")
                    .danger()
                    .disabled(!has_sel)
                    .on_click(cx.listener(|this, _, w, cx| this.start(Mode::ConfirmDelete, w, cx))),
            );

        let name = self.selected.clone().unwrap_or_default();
        let panel = match self.mode {
            Mode::List => None,
            mode => {
                let prompt = match mode {
                    Mode::Rename => format!("New name for \"{name}\":"),
                    Mode::Merge => format!("Merge \"{name}\" into which tag?"),
                    _ => format!("Delete \"{name}\" from all photos?"),
                };
                let mut row = div().flex().flex_row().gap_2().items_center();
                if mode != Mode::ConfirmDelete {
                    row = row.child(div().flex_1().child(Input::new(&self.input)));
                }
                let ok = Button::new("tm-ok")
                    .label(if mode == Mode::ConfirmDelete { "Delete" } else { "OK" })
                    .on_click(cx.listener(|this, _, w, cx| this.apply(w, cx)));
                let ok = if mode == Mode::ConfirmDelete { ok.danger() } else { ok.primary() };
                row = row.child(ok).child(
                    Button::new("tm-cancel").label("Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.mode = Mode::List;
                        this.error = None;
                        cx.notify();
                    })),
                );
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_color(rgb(0xdddddd)).child(prompt))
                        .child(row)
                        .children(self.error.clone().map(|e| div().text_color(rgb(0xe06060)).child(e))),
                )
            }
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .child(buttons)
            .children(panel)
            .child(
                div()
                    .id("tm-list")
                    .h(px(340.0))
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(rgb(0x303036))
                    .bg(rgb(0x202024))
                    .children(list),
            )
    }
}
