//! Settings pane: viewer keyboard shortcuts.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

/// Action label, setting key, default GDK key name.
const ACTIONS: [(&str, &str, &str); 4] = [
    ("Previous image", "keybind.prev", "Left"),
    ("Next image", "keybind.next", "Right"),
    ("Rotate 90°", "keybind.rotate", "r"),
    ("Close viewer", "keybind.close", "Escape"),
];

pub struct ShortcutsPane {
    shared: Arc<Shared>,
    names: Vec<String>,
    capturing: Option<usize>,
    focus: FocusHandle,
}

impl EventEmitter<SettingsEvent> for ShortcutsPane {}

/// Map a GPUI key name to a GDK key name.
fn gpui_to_gdk(key: &str) -> Option<String> {
    let n = match key {
        "left" => "Left",
        "right" => "Right",
        "up" => "Up",
        "down" => "Down",
        "escape" => "Escape",
        "enter" => "Return",
        "backspace" => "BackSpace",
        "delete" => "Delete",
        "tab" => "Tab",
        "pageup" => "Page_Up",
        "pagedown" => "Page_Down",
        "home" => "Home",
        "end" => "End",
        "insert" => "Insert",
        "space" => "space",
        "" => return None,
        other => {
            let mut c = other.chars();
            let first = c.next()?;
            if first == 'f' && other.len() > 1 && other[1..].chars().all(|d| d.is_ascii_digit()) {
                return Some(other.to_uppercase());
            }
            if other.chars().count() == 1 {
                return Some(other.to_string());
            }
            return None;
        }
    };
    Some(n.to_string())
}

impl ShortcutsPane {
    pub fn new(shared: Arc<Shared>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let names = ACTIONS
            .iter()
            .map(|(_, key, def)| {
                let v = s::get_str(&shared, key, "");
                if v.is_empty() {
                    def.to_string()
                } else {
                    v
                }
            })
            .collect();
        ShortcutsPane {
            shared,
            names,
            capturing: None,
            focus: cx.focus_handle(),
        }
    }

    fn store(&mut self, i: usize, name: String) {
        s::set_str(&self.shared, ACTIONS[i].1, &name);
        self.names[i] = name;
    }
}

impl Render for ShortcutsPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut pane = s::pane()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                let Some(i) = this.capturing else { return };
                this.capturing = None;
                let key = e.keystroke.key.as_str();
                if key != "escape" {
                    if let Some(name) = gpui_to_gdk(key) {
                        this.store(i, name);
                    }
                }
                cx.notify();
                cx.stop_propagation();
            }))
            .child(s::hint("Viewer keyboard shortcuts."));
        for (i, (label, _, _)) in ACTIONS.iter().enumerate() {
            let waiting = self.capturing == Some(i);
            let shown = if waiting {
                "Press a key (Escape to cancel)".to_string()
            } else {
                self.names[i].clone()
            };
            pane = pane.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().w(px(140.0)).child(*label))
                    .child(div().w(px(200.0)).child(shown))
                    .child(s::button(
                        SharedString::from(format!("change-{i}")),
                        "Change…",
                        cx.listener(move |this, _, window, cx| {
                            this.capturing = Some(i);
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }),
                    )),
            );
        }
        pane.child(s::button(
            "reset-keys",
            "Reset to Defaults",
            cx.listener(|this, _, _, cx| {
                this.capturing = None;
                for (i, (_, _, def)) in ACTIONS.iter().enumerate() {
                    this.store(i, def.to_string());
                }
                cx.notify();
            }),
        ))
    }
}
