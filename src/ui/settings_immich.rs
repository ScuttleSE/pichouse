//! Settings pane: Immich servers.

use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::ImmichServer;
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct ImmichPane {
    shared: Arc<Shared>,
    servers: Vec<ImmichServer>,
    editing_id: i64,
    name: Entity<InputState>,
    url: Entity<InputState>,
    key: Entity<InputState>,
    page_size: Entity<InputState>,
    status: String,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for ImmichPane {}

impl ImmichPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (page_size, sub) = s::bound_input(
            &shared,
            prefs::KEY_IMMICH_PAGE_SIZE,
            &prefs::DEFAULT_IMMICH_PAGE_SIZE.to_string(),
            s::int_range(10, 1000),
            None,
            window,
            cx,
        );
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("My Immich"));
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("http://host:2283"));
        let key = cx.new(|cx| InputState::new(window, cx).placeholder("API key"));
        let servers = shared.lib.immich_servers().unwrap_or_default();
        ImmichPane {
            shared,
            servers,
            editing_id: 0,
            name,
            url,
            key,
            page_size,
            status: String::new(),
            _subs: vec![sub],
        }
    }

    fn set_form(&mut self, name: &str, url: &str, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |i, cx| i.set_value(name.to_string(), window, cx));
        self.url.update(cx, |i, cx| i.set_value(url.to_string(), window, cx));
        self.key.update(cx, |i, cx| i.set_value(key.to_string(), window, cx));
    }

    fn reload(&mut self) {
        self.servers = self.shared.lib.immich_servers().unwrap_or_default();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        let url = self.url.read(cx).value().trim().to_string();
        let key = self.key.read(cx).value().trim().to_string();
        if name.is_empty() || url.is_empty() {
            self.status = "Enter a name and a URL.".into();
            cx.notify();
            return;
        }
        let res = if self.editing_id == 0 {
            self.shared.lib.add_immich_server(&name, &url, &key).map(|srv| {
                self.editing_id = srv.id;
            })
        } else {
            self.shared.lib.update_immich_server(self.editing_id, &name, &url, &key)
        };
        match res {
            Ok(()) => {
                self.reload();
                self.status = "Saved.".into();
                cx.emit(SettingsEvent::LibraryChanged);
            }
            Err(e) => {
                self.status = format!("Error: {e}");
                cx.emit(SettingsEvent::Status(self.status.clone()));
            }
        }
        cx.notify();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_id == 0 {
            return;
        }
        if let Err(e) = self.shared.lib.delete_immich_server(self.editing_id) {
            self.status = format!("Error: {e}");
            cx.emit(SettingsEvent::Status(self.status.clone()));
            cx.notify();
            return;
        }
        let _ = pichouse::db::remove_immich_thumbs_for_server(self.editing_id);
        self.editing_id = 0;
        self.set_form("", "", "", window, cx);
        self.reload();
        self.status = "Deleted.".into();
        cx.emit(SettingsEvent::LibraryChanged);
        cx.notify();
    }
}

impl Render for ImmichPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .flex()
            .flex_col()
            .max_h(px(160.0))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(0x303036));
        for srv in self.servers.iter() {
            let id = srv.id;
            let on = id == self.editing_id;
            let label = format!("{}  ({})", srv.name, srv.base_url);
            list = list.child(
                div()
                    .id(("immich-srv", id as usize))
                    .px_2()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!on, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Ok(Some(srv)) = this.shared.lib.immich_server(id) {
                            this.editing_id = srv.id;
                            this.set_form(&srv.name, &srv.base_url, &srv.api_key, window, cx);
                            this.status.clear();
                            cx.notify();
                        }
                    }))
                    .child(label),
            );
        }
        s::pane()
            .child(s::hint(
                "Connect to one or more Immich servers. Browse their albums in the library \
                 sidebar. The API key is stored in plain text.",
            ))
            .child(list)
            .child(s::row("Name", s::field(&self.name, 320.0)))
            .child(s::row("URL", s::field(&self.url, 320.0)))
            .child(s::row("API key", s::field(&self.key, 320.0)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(s::button(
                        "immich-new",
                        "New",
                        cx.listener(|this, _, window, cx| {
                            this.editing_id = 0;
                            this.set_form("", "", "", window, cx);
                            this.status.clear();
                            cx.notify();
                        }),
                    ))
                    .child(s::button(
                        "immich-save",
                        "Save",
                        cx.listener(|this, _, _, cx| this.save(cx)),
                    ))
                    .child(s::button(
                        "immich-delete",
                        "Delete",
                        cx.listener(|this, _, window, cx| this.delete(window, cx)),
                    ))
                    .child(s::button(
                        "immich-test",
                        "Test Connection",
                        cx.listener(|this, _, _, cx| {
                            let url = this.url.read(cx).value().trim().to_string();
                            let key = this.key.read(cx).value().trim().to_string();
                            this.status = "Testing… The result shows in the main window status bar.".into();
                            cx.notify();
                            cx.emit(SettingsEvent::ImmichTest(url, key))
                        }),
                    )),
            )
            .child(s::hint(self.status.clone()))
            .child(s::section("Albums"))
            .child(s::row("Album page size", s::field(&self.page_size, 80.0)))
            .child(div().flex().child(s::button(
                "immich-clear-cache",
                "Clear Immich Thumbnail Cache",
                cx.listener(|_, _, _, cx| {
                    let msg = match pichouse::db::remove_all_immich_thumb_databases() {
                        Ok(()) => "Immich thumbnail cache cleared.".to_string(),
                        Err(e) => format!("Error: {e}"),
                    };
                    cx.emit(SettingsEvent::Status(msg));
                }),
            )))
    }
}
