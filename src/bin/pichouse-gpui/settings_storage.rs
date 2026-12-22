//! Settings pane: Storage.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct StoragePane {
    current: String,
}

impl EventEmitter<SettingsEvent> for StoragePane {}

impl StoragePane {
    pub fn new(_shared: Arc<Shared>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        StoragePane {
            current: db::data_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        }
    }

    fn choose(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let p = path.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| {
                match db::write_configured_data_dir(&p) {
                    Ok(()) => {
                        this.current = p;
                        cx.emit(SettingsEvent::Status(
                            "Data location updated. Restart pichouse for it to take effect."
                                .into(),
                        ));
                    }
                    Err(e) => cx.emit(SettingsEvent::Status(format!(
                        "Data location not changed: {e}"
                    ))),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for StoragePane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        s::pane()
            .child(s::hint(
                "Where the pichouse databases are stored. Takes effect after restart.",
            ))
            .child(div().text_sm().child(self.current.clone()))
            .child(s::button(
                "choose-data-dir",
                "Choose Folder…",
                cx.listener(|this, _, _, cx| this.choose(cx)),
            ))
    }
}
