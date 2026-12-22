//! Configurable viewer keys. The settings store GDK key names, for example
//! "Left" or "r", so the GTK and GPUI builds share them. This module maps
//! GDK names to GPUI key names.

use pichouse::db::Library;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Prev,
    Next,
    Rotate,
    Close,
}

const ALL: [(Action, &str, &str); 4] = [
    (Action::Prev, "keybind.prev", "Left"),
    (Action::Next, "keybind.next", "Right"),
    (Action::Rotate, "keybind.rotate", "r"),
    (Action::Close, "keybind.close", "Escape"),
];

pub struct Shortcuts {
    keys: Vec<(Action, String)>,
}

impl Shortcuts {
    pub fn load(lib: &Library) -> Shortcuts {
        let keys = ALL
            .iter()
            .map(|(a, key, def)| {
                let name = lib.get_setting(key, "").unwrap_or_default();
                let name = if name.is_empty() { def.to_string() } else { name };
                (*a, gdk_to_gpui(&name))
            })
            .collect();
        Shortcuts { keys }
    }

    /// The action for a GPUI key name. Upper case letters match too.
    pub fn action(&self, key: &str) -> Option<Action> {
        let key = key.to_lowercase();
        self.keys.iter().find(|(_, k)| *k == key).map(|(a, _)| *a)
    }
}

/// Map a GDK key name to a GPUI key name.
pub fn gdk_to_gpui(name: &str) -> String {
    let n = match name {
        "Left" => "left",
        "Right" => "right",
        "Up" => "up",
        "Down" => "down",
        "Escape" => "escape",
        "Return" | "KP_Enter" => "enter",
        "BackSpace" => "backspace",
        "Delete" => "delete",
        "Tab" => "tab",
        "Page_Up" | "Prior" => "pageup",
        "Page_Down" | "Next" => "pagedown",
        "Home" => "home",
        "End" => "end",
        "Insert" => "insert",
        other => return other.to_lowercase(),
    };
    n.to_string()
}
