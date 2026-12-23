//! Dialogs of the sidebar: a text input dialog and confirmation dialogs.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;

/// Ask for a name. `done` runs with the trimmed, non-empty text. Enter works
/// like the OK button.
pub fn input_dialog(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    ok_label: &'static str,
    initial: String,
    done: Rc<dyn Fn(String, &mut App)>,
) {
    let title = title.into();
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(initial));
    let handle = window.window_handle();
    {
        let done = done.clone();
        cx.subscribe(&input, move |input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let name = input.read(cx).value().trim().to_string();
                if !name.is_empty() {
                    done(name, cx);
                    let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                }
            }
        })
        .detach();
    }
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let ok = {
            let input = input.clone();
            let done = done.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                if !name.is_empty() {
                    done(name, cx);
                    window.close_dialog(cx);
                }
            }
        };
        dialog
            .title(title.clone())
            .w(px(420.0))
            .child(div().py_2().child(Input::new(&input)))
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("ok").primary().label(ok_label).on_click(ok)),
            )
    });
}

/// Ask for a confirmation. `done` runs when the user presses the OK button.
pub fn confirm_dialog(
    window: &mut Window,
    cx: &mut App,
    title: &'static str,
    text: String,
    ok_label: &'static str,
    done: Rc<dyn Fn(&mut Window, &mut App)>,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let done = done.clone();
        alert
            .title(title)
            .description(text.clone())
            .confirm()
            .ok_text(ok_label)
            .on_ok(move |_, window, cx| {
                done(window, cx);
                true
            })
    });
}
