//! Settings pane: Appearance.

use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

const DEFAULT_STEP_MS: u32 = 1000;

pub struct AppearancePane {
    shared: Arc<Shared>,
    theme: bool,
    step: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for AppearancePane {}

fn secs_text(ms: u32) -> String {
    format!("{:.1}", ms as f64 / 1000.0)
}

impl AppearancePane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ms = s::get_num(&shared, prefs::KEY_TOOLTIP_PATH_STEP_MS, DEFAULT_STEP_MS).max(100);
        let step = cx.new(|cx| InputState::new(window, cx).default_value(secs_text(ms)));
        let sh = shared.clone();
        let sub = cx.subscribe_in(&step, window, move |_, state, e: &InputEvent, window, cx| {
            if !matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let text = state.read(cx).value().to_string();
            let old = s::get_num(&sh, prefs::KEY_TOOLTIP_PATH_STEP_MS, DEFAULT_STEP_MS).max(100);
            match text.trim().parse::<f64>() {
                Ok(v) => {
                    let ms = ((v.clamp(0.2, 5.0)) * 1000.0).round() as u32;
                    s::set_str(&sh, prefs::KEY_TOOLTIP_PATH_STEP_MS, &ms.to_string());
                    state.update(cx, |st, cx| st.set_value(secs_text(ms), window, cx));
                    if ms != old {
                        cx.emit(SettingsEvent::GridChanged);
                    }
                }
                Err(_) => state.update(cx, |st, cx| st.set_value(secs_text(old), window, cx)),
            }
        });
        AppearancePane {
            theme: s::get_bool(&shared, prefs::KEY_THEME_OVERRIDE, true),
            shared,
            step,
            _subs: vec![sub],
        }
    }
}

impl Render for AppearancePane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        s::pane()
            .child(s::hint("Appearance"))
            .child(s::checkbox(
                "theme",
                "Use recommended theme (Adwaita)",
                self.theme,
                cx.listener(|this, v: &bool, _, cx| {
                    this.theme = *v;
                    s::set_bool(&this.shared, prefs::KEY_THEME_OVERRIDE, *v);
                    cx.emit(SettingsEvent::PrefsChanged);
                    cx.notify();
                }),
            ))
            .child(s::hint(
                "This option only changes the GTK version. The GPUI version has its own \
                 theme and ignores it. The setting is shared with the GTK version.",
            ))
            .child(s::row(
                "Shift tooltip: add one parent folder every (seconds, 0.2 to 5)",
                s::field(&self.step, 80.0),
            ))
    }
}
