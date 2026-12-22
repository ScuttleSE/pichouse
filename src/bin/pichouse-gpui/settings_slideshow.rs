//! Settings pane: Slideshow.

use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct SlideshowPane {
    shared: Arc<Shared>,
    secs: Entity<InputState>,
    shuffle: bool,
    looped: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SlideshowPane {}

impl SlideshowPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (secs, sub) = s::bound_input(
            &shared,
            prefs::KEY_SLIDESHOW_SECS,
            &prefs::DEFAULT_SLIDESHOW_SECS.to_string(),
            s::int_range(1, 120),
            None,
            window,
            cx,
        );
        SlideshowPane {
            shuffle: s::get_bool(&shared, prefs::KEY_SLIDESHOW_SHUFFLE, false),
            looped: s::get_bool(&shared, prefs::KEY_SLIDESHOW_LOOP, true),
            shared,
            secs,
            _subs: vec![sub],
        }
    }
}

impl Render for SlideshowPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        s::pane()
            .child(s::hint("Slideshow playback options."))
            .child(s::row("Seconds per image", s::field(&self.secs, 80.0)))
            .child(s::checkbox(
                "shuffle",
                "Shuffle",
                self.shuffle,
                cx.listener(|this, v: &bool, _, cx| {
                    this.shuffle = *v;
                    s::set_bool(&this.shared, prefs::KEY_SLIDESHOW_SHUFFLE, *v);
                    cx.notify();
                }),
            ))
            .child(s::checkbox(
                "loop",
                "Loop",
                self.looped,
                cx.listener(|this, v: &bool, _, cx| {
                    this.looped = *v;
                    s::set_bool(&this.shared, prefs::KEY_SLIDESHOW_LOOP, *v);
                    cx.notify();
                }),
            ))
    }
}
