//! Settings pane: Library Folders.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct FoldersPane {
    shared: Arc<Shared>,
    folders: Vec<String>,
    selected: Option<usize>,
    pending: Option<usize>,
    confirm_remove: bool,
    autoscan: bool,
    videos: bool,
}

impl EventEmitter<SettingsEvent> for FoldersPane {}

impl FoldersPane {
    pub fn new(shared: Arc<Shared>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut pane = FoldersPane {
            videos: shared.lib.discover_videos(),
            autoscan: s::get_bool(&shared, prefs::KEY_AUTOSCAN_ON_ADD, true),
            shared,
            folders: Vec::new(),
            selected: None,
            pending: None,
            confirm_remove: false,
        };
        pane.reload(cx);
        pane
    }

    /// Read the folder list in the background.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let folders = bg
                .spawn(async move {
                    lib.library_folders()
                        .map(|v| v.into_iter().map(|f| f.path).collect::<Vec<_>>())
                        .unwrap_or_default()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.selected = this.selected.filter(|i| *i < folders.len());
                this.folders = folders;
                this.confirm_remove = false;
                this.update_pending(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Count the photos that wait for enrichment under the selected folder.
    fn update_pending(&mut self, cx: &mut Context<Self>) {
        self.pending = None;
        let Some(path) = self.selected.and_then(|i| self.folders.get(i).cloned()) else {
            return;
        };
        let lib = self.shared.lib.clone();
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let n = bg
                .spawn(async move {
                    lib.photos_needing_enrichment_under(&p).map(|v| v.len()).unwrap_or(0)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let cur = this.selected.and_then(|i| this.folders.get(i));
                if cur == Some(&path) {
                    this.pending = Some(n);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn add_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add Folder".into()),
        });
        let lib = self.shared.lib.clone();
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let p = path.to_string_lossy().to_string();
            let res = bg
                .spawn(async move {
                    if let Some(par) = path.parent() {
                        let _ = lib.set_setting(prefs::KEY_LAST_LIB_DIR, &par.to_string_lossy());
                    }
                    lib.add_library_folder(&p).map(|_| p).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(p) => {
                        cx.emit(SettingsEvent::LibraryChanged);
                        if this.autoscan {
                            cx.emit(SettingsEvent::EnrichRoot { path: p.clone(), after_reconcile: true });
                        }
                        let msg = format!("Added {p}");
                        cx.emit(SettingsEvent::Status(msg));
                    }
                    Err(e) => cx.emit(SettingsEvent::Status(format!("Cannot add folder: {e}"))),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    fn remove_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected.and_then(|i| self.folders.get(i).cloned()) else {
            return;
        };
        if !self.confirm_remove {
            self.confirm_remove = true;
            cx.notify();
            return;
        }
        self.confirm_remove = false;
        let lib = self.shared.lib.clone();
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let p = path.clone();
            let res = bg
                .spawn(async move { lib.remove_library_folder(&p).map_err(|e| e.to_string()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match res {
                    Ok(()) => {
                        cx.emit(SettingsEvent::LibraryChanged);
                        cx.emit(SettingsEvent::Status(format!("Removed {path}")));
                    }
                    Err(e) => cx.emit(SettingsEvent::Status(format!("Cannot remove folder: {e}"))),
                }
                this.reload(cx);
            });
        })
        .detach();
    }
}

impl Render for FoldersPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id("folder-list")
            .h(px(220.0))
            .overflow_y_scroll()
            .border_1()
            .border_color(rgb(0x303036))
            .rounded_sm()
            .bg(rgb(0x202024));
        for (i, f) in self.folders.iter().enumerate() {
            let on = self.selected == Some(i);
            list = list.child(
                div()
                    .id(("folder", i))
                    .px_2()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!on, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(i);
                        this.confirm_remove = false;
                        this.update_pending(cx);
                        cx.notify();
                    }))
                    .child(f.clone()),
            );
        }

        let remove_label = if self.confirm_remove {
            "Confirm: delete scanned entries"
        } else {
            "Remove"
        };
        let pending_text = match (self.selected, self.pending) {
            (Some(_), Some(n)) => format!("{n} pending"),
            _ => String::new(),
        };
        let can_scan = self.pending.unwrap_or(0) > 0;
        let mut scan = s::button("scan-now", "Scan Thumbnails Now", cx.listener(|this, _, _, cx| {
            if let Some(path) = this.selected.and_then(|i| this.folders.get(i).cloned()) {
                cx.emit(SettingsEvent::EnrichRoot { path, after_reconcile: false });
            }
        }));
        if !can_scan {
            scan = scan.opacity(0.5);
        }

        s::pane()
            .child(s::hint("Folders added here are scanned into your library."))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(s::button(
                        "add-folder",
                        "Add Folder…",
                        cx.listener(|this, _, _, cx| this.add_folder(cx)),
                    ))
                    .child(s::button(
                        "remove-folder",
                        remove_label,
                        cx.listener(|this, _, _, cx| this.remove_selected(cx)),
                    )),
            )
            .child(s::checkbox(
                "videos", "Discover videos (MP4, MKV, MOV, M4V, WebM, MTS, M2TS, TS, AVI, WMV, MPG, MPEG, FLV)", self.videos,
                cx.listener(|this, v: &bool, _, cx| {
                    let lib = this.shared.lib.clone();
                    let enabled = *v;
                    let bg = cx.background_executor().clone();
                    cx.spawn(async move |this, cx| {
                        let result = bg.spawn(async move { lib.set_discover_videos(enabled) }).await;
                        let _ = this.update(cx, |this, cx| match result {
                            Ok(()) => {
                                this.videos = enabled;
                                cx.emit(SettingsEvent::LibraryChanged);
                                cx.notify();
                            }
                            Err(e) => cx.emit(SettingsEvent::Status(e.to_string())),
                        });
                    }).detach();
                }),
            ))
            .child(s::checkbox(
                "autoscan",
                "Scan folders immediately after adding",
                self.autoscan,
                cx.listener(|this, v: &bool, _, cx| {
                    this.autoscan = *v;
                    s::set_bool(&this.shared, prefs::KEY_AUTOSCAN_ON_ADD, *v);
                    cx.notify();
                }),
            ))
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(scan)
                    .child(s::hint(pending_text)),
            )
    }
}
