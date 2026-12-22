//! Settings pane: stub. A subagent replaces this file.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct AppearancePane {
    _shared: Arc<Shared>,
}

impl EventEmitter<SettingsEvent> for AppearancePane {}

impl AppearancePane {
    pub fn new(shared: Arc<Shared>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        AppearancePane { _shared: shared }
    }
}

impl Render for AppearancePane {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        s::pane().child(s::hint("Not yet ported."))
    }
}
