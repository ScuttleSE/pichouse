//! Settings pane: stub. A subagent replaces this file.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct PtrPane {
    _shared: Arc<Shared>,
}

impl EventEmitter<SettingsEvent> for PtrPane {}

impl PtrPane {
    pub fn new(shared: Arc<Shared>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        PtrPane { _shared: shared }
    }
}

impl Render for PtrPane {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        s::pane().child(s::hint("Not yet ported."))
    }
}
