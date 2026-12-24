//! Settings pane: Thumbnails.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::sidebar_dialogs::confirm_dialog;
use crate::Shared;

const SIZE_LABELS: [&str; 4] = ["Smallest", "Small", "Large", "Largest"];

pub struct ThumbsPane {
    sort: Option<crate::grid_sort::Order>,
    video_stats: String,
    shared: Arc<Shared>,
    sizes: Vec<Entity<InputState>>,
    margin: Entity<InputState>,
    step: Entity<InputState>,
    glide: Entity<InputState>,
    new_days: Entity<InputState>,
    clip_side: Entity<InputState>,
    clip_jpeg: bool,
    crop: bool,
    fade: bool,
    smooth: bool,
    regen: bool,
    save_all: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for ThumbsPane {}

/// A `check` for `bound_input`: a number in `lo..=hi`, stored with two decimals.
fn float_range(lo: f64, hi: f64) -> impl Fn(&str) -> Option<String> {
    move |s| s.trim().parse::<f64>().ok().map(|v| format!("{:.2}", v.clamp(lo, hi)))
}

impl ThumbsPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sizes_now = prefs::Prefs::load(&shared.lib).sizes;
        let sizes = (0..4)
            .map(|i| {
                let v = sizes_now.get(i).copied().unwrap_or(160);
                cx.new(|cx| InputState::new(window, cx).default_value(v.to_string()))
            })
            .collect();
        let mut subs = Vec::new();
        let (margin, sub) = s::bound_input(
            &shared,
            prefs::KEY_GRID_CELL_MARGIN,
            "2",
            s::int_range(0, 24),
            Some(SettingsEvent::GridChanged),
            window,
            cx,
        );
        subs.push(sub);
        let (step, sub) = s::bound_input(
            &shared,
            prefs::KEY_SCROLL_STEP,
            "1.0",
            float_range(0.5, 3.0),
            Some(SettingsEvent::GridChanged),
            window,
            cx,
        );
        subs.push(sub);
        let (glide, sub) = s::bound_input(
            &shared,
            prefs::KEY_SCROLL_GLIDE,
            "0.35",
            float_range(0.1, 1.0),
            Some(SettingsEvent::GridChanged),
            window,
            cx,
        );
        subs.push(sub);
        let (new_days, sub) = s::bound_input(
            &shared,
            prefs::KEY_NEW_MAX_AGE_DAYS,
            "14",
            s::int_range(1, 365),
            Some(SettingsEvent::PrefsChanged),
            window,
            cx,
        );
        subs.push(sub);
        let (clip_side, sub) = s::bound_input(
            &shared,
            prefs::KEY_CLIP_SMALL_SIDE,
            "1280",
            s::int_range(64, 8192),
            None,
            window,
            cx,
        );
        subs.push(sub);
        ThumbsPane {
            sort: crate::grid_sort::global(&shared.lib),
            video_stats: "".into(),
            clip_jpeg: s::get_bool(&shared, prefs::KEY_CLIP_JPEG, false),
            clip_side,
            crop: s::get_bool(&shared, prefs::KEY_GRID_CROP, true),
            fade: s::get_bool(&shared, prefs::KEY_GRID_HOVER_FADE, true),
            smooth: s::get_bool(&shared, prefs::KEY_SCROLL_SMOOTH, true),
            regen: s::get_bool(&shared, prefs::KEY_REGEN_ON_MOVE, false),
            save_all: s::get_bool(&shared, prefs::KEY_SAVE_ALL_SIZES, false),
            shared,
            sizes,
            margin,
            step,
            glide,
            new_days,
            _subs: subs,
        }
    }

    fn apply_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vals: Vec<i32> = self
            .sizes
            .iter()
            .map(|e| e.read(cx).value().trim().parse::<i32>().unwrap_or(160).clamp(32, 2048))
            .collect();
        for (e, v) in self.sizes.iter().zip(&vals) {
            e.update(cx, |st, cx| st.set_value(v.to_string(), window, cx));
        }
        s::set_str(&self.shared, prefs::KEY_THUMB_SIZES, &prefs::format_sizes(&vals));
        cx.emit(SettingsEvent::PrefsChanged);
    }

    fn video_cache(&mut self, clear: bool, cx: &mut Context<Self>) {
        let result = self.shared.videos.maintenance(clear);
        self.video_stats = "Reading the video cache…".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = result.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.video_stats = match result {
                    Ok(Ok((n, bytes))) => {
                        if clear { cx.emit(SettingsEvent::GridChanged); }
                        format!("{n} video thumbnails, {:.2} MiB of JPEG data", bytes as f64 / 1048576.)
                    }
                    Ok(Err(e)) => format!("Video cache error: {e}"),
                    Err(_) => "The video worker stopped.".into(),
                };
                cx.notify();
            });
        }).detach();
    }

    fn clear_cache(&mut self, cx: &mut Context<Self>) {
        let shared = self.shared.clone();
        let work = cx.background_executor().spawn(async move { shared.gen.clear_all() });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |_, cx| {
                let msg = match r {
                    Ok(()) => "Thumbnail cache cleared.".to_string(),
                    Err(e) => format!("Could not clear the thumbnail cache: {e}"),
                };
                cx.emit(SettingsEvent::Status(msg));
                cx.emit(SettingsEvent::LibraryChanged);
            });
        })
        .detach();
    }

    /// Ask which empty albums and gone folders to remove, then remove them.
    fn remove_empty_albums(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui_kit::component::button::{Button, ButtonVariants};
        use gpui_kit::component::checkbox::Checkbox;
        use gpui_kit::component::Disableable;
        use gpui_kit::component::WindowExt;
        use std::cell::Cell;
        let lib = &self.shared.lib;
        let n_emptied = lib.empty_albums(true, false).map(|v| v.len()).unwrap_or(0);
        let n_never = lib.empty_albums(false, true).map(|v| v.len()).unwrap_or(0);
        let n_folders = lib.empty_gone_folders().map(|v| v.len()).unwrap_or(0);
        if n_emptied + n_never + n_folders == 0 {
            cx.emit(SettingsEvent::Status("No empty albums or folders to remove.".into()));
            return;
        }
        let picks = Rc::new([Cell::new(n_emptied > 0), Cell::new(false), Cell::new(n_folders > 0)]);
        let me = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let mut body = div()
                .flex()
                .flex_col()
                .gap_2()
                .py_2()
                .child("Remove these empty items from the library? Files on disk are not touched.");
            let rows = [
                (format!("Albums with no photos left ({n_emptied})"), n_emptied),
                (format!("Albums that never had folders ({n_never})"), n_never),
                (format!("Folders with no photos that are gone from disk ({n_folders})"), n_folders),
            ];
            for (i, (label, n)) in rows.into_iter().enumerate() {
                let picks = picks.clone();
                body = body.child(
                    Checkbox::new(("empty-pick", i))
                        .label(label)
                        .checked(picks[i].get())
                        .disabled(n == 0)
                        .on_click(move |v, window, _| {
                            picks[i].set(*v);
                            window.refresh();
                        }),
                );
            }
            let any = picks.iter().any(|c| c.get());
            let picks = picks.clone();
            let me = me.clone();
            dialog.title("Remove Empty Albums").w(px(440.0)).child(body).footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("remove").danger().label("Remove").disabled(!any).on_click(move |_, window, cx| {
                        let (a, b, c) = (picks[0].get(), picks[1].get(), picks[2].get());
                        window.close_dialog(cx);
                        let _ = me.update(cx, |this, cx| {
                            let msg = match this.shared.lib.delete_empty_albums_and_folders(a, b, c) {
                                Ok((na, nf)) => format!("Removed {na} albums and {nf} folders."),
                                Err(e) => format!("Remove failed: {e}"),
                            };
                            cx.emit(SettingsEvent::LibraryChanged);
                            cx.emit(SettingsEvent::Status(msg));
                        });
                    })),
            )
        });
    }

    fn cleanup_missing(&mut self, cx: &mut Context<Self>) {
        let shared = self.shared.clone();
        let work = cx
            .background_executor()
            .spawn(async move { shared.lib.missing_photo_count().unwrap_or(0) });
        cx.spawn(async move |this, cx| {
            let n = work.await;
            let _ = this.update(cx, |_, cx| {
                if n == 0 {
                    cx.emit(SettingsEvent::Status("No missing photos to remove.".into()));
                    return;
                }
                let this = cx.entity();
                let text = format!(
                    "Permanently delete {n} missing photo(s) from the library? Their tags and \
                     album memberships are also removed. This does not touch any files on disk."
                );
                let window = cx.active_window();
                let Some(window) = window else { return };
                let _ = window.update(cx, |_, window, cx| {
                    confirm_dialog(
                        window,
                        cx,
                        "Clean up missing",
                        text,
                        "Delete",
                        Rc::new(move |_, cx| {
                            this.update(cx, |this, cx| this.delete_missing(cx));
                        }),
                    );
                });
            });
        })
        .detach();
    }

    fn delete_missing(&mut self, cx: &mut Context<Self>) {
        let shared = self.shared.clone();
        let work = cx.background_executor().spawn(async move { shared.lib.delete_missing_photos() });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |_, cx| {
                let msg = match r {
                    Ok(n) => format!("Removed {n} missing photo(s)."),
                    Err(e) => format!("Could not remove missing photos: {e}"),
                };
                cx.emit(SettingsEvent::Status(msg));
                cx.emit(SettingsEvent::LibraryChanged);
            });
        })
        .detach();
    }

    fn recount_faces(&mut self, cx: &mut Context<Self>) {
        let shared = self.shared.clone();
        let work = cx.background_executor().spawn(async move { shared.lib.rebuild_unassigned_faces() });
        cx.spawn(async move |this, cx| {
            let r = work.await;
            let _ = this.update(cx, |_, cx| {
                match r {
                    Ok(()) => {
                        cx.emit(SettingsEvent::Status("Unassigned faces counted again.".into()));
                        cx.emit(SettingsEvent::LibraryChanged);
                    }
                    Err(e) => cx.emit(SettingsEvent::Status(format!("Recount failed: {e}"))),
                }
            });
        })
        .detach();
    }
}

impl Render for ThumbsPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pref = crate::grid_sort::Preference { order: self.sort, inherited: self.sort.is_none() };
        let mut p = s::pane()
            .child(s::section("Global sort order"))
            .child(crate::grid_sort::controls(cx, pref, true, |this, order, cx| {
                if let Err(e) = this.shared.lib.set_setting(prefs::KEY_SORT_ORDER, crate::grid_sort::value(order)) {
                    cx.emit(SettingsEvent::Status(format!("Cannot save the sort order: {e}")));
                    return;
                }
                this.sort = order;
                cx.emit(SettingsEvent::SortChanged);
                cx.notify();
            }))
            .child(s::hint("Individual folders, albums, people and characters can use a different order."))
            .child(s::section("Thumbnail sizes"))
            .child(s::hint("Thumbnail slider preset sizes (pixels)."));
        for (i, label) in SIZE_LABELS.iter().enumerate() {
            p = p.child(s::row(*label, s::field(&self.sizes[i], 90.0)));
        }
        p = p
            .child(s::button(
                "apply-sizes",
                "Apply Sizes",
                cx.listener(|this, _, window, cx| this.apply_sizes(window, cx)),
            ))
            .child(s::checkbox(
                "crop",
                "Crop thumbnails to fill the square cell",
                self.crop,
                cx.listener(|this, v: &bool, _, cx| {
                    this.crop = *v;
                    s::set_bool(&this.shared, prefs::KEY_GRID_CROP, *v);
                    cx.emit(SettingsEvent::GridChanged);
                    cx.notify();
                }),
            ))
            .child(s::checkbox(
                "fade",
                "Fade to the whole photo on mouseover",
                self.fade,
                cx.listener(|this, v: &bool, _, cx| {
                    this.fade = *v;
                    s::set_bool(&this.shared, prefs::KEY_GRID_HOVER_FADE, *v);
                    cx.emit(SettingsEvent::GridChanged);
                    cx.notify();
                }),
            ))
            .child(s::row("Thumbnail margin (px)", s::field(&self.margin, 80.0)))
            .child(s::checkbox(
                "smooth",
                "Smooth scrolling (mouse wheel)",
                self.smooth,
                cx.listener(|this, v: &bool, _, cx| {
                    this.smooth = *v;
                    s::set_bool(&this.shared, prefs::KEY_SCROLL_SMOOTH, *v);
                    cx.emit(SettingsEvent::GridChanged);
                    cx.notify();
                }),
            ))
            .child(s::row("Step size (0.5 to 3.0)", s::field(&self.step, 80.0)))
            .child(s::row("Glide in seconds (0.1 to 1.0)", s::field(&self.glide, 80.0)))
            .child(s::section("Generation"))
            .child(s::checkbox(
                "regen",
                "Regenerate thumbnails when moving the slider",
                self.regen,
                cx.listener(|this, v: &bool, _, cx| {
                    this.regen = *v;
                    s::set_bool(&this.shared, prefs::KEY_REGEN_ON_MOVE, *v);
                    cx.emit(SettingsEvent::PrefsChanged);
                    cx.notify();
                }),
            ))
            .child(s::checkbox(
                "save-all",
                "Cache all sizes on generation",
                self.save_all,
                cx.listener(|this, v: &bool, _, cx| {
                    this.save_all = *v;
                    s::set_bool(&this.shared, prefs::KEY_SAVE_ALL_SIZES, *v);
                    cx.emit(SettingsEvent::PrefsChanged);
                    cx.notify();
                }),
            ))
            .child(s::row("New Files window (days)", s::field(&self.new_days, 80.0)))
            .child(s::section("Clipboard"))
            .child(s::row("\"Copy small image\" long side (px)", s::field(&self.clip_side, 80.0)))
            .child(s::checkbox(
                "clip-jpeg",
                "Copy images as JPEG (else PNG)",
                self.clip_jpeg,
                cx.listener(|this, v: &bool, _, cx| {
                    this.clip_jpeg = *v;
                    s::set_bool(&this.shared, prefs::KEY_CLIP_JPEG, *v);
                    cx.notify();
                }),
            ))
            .child(s::section("Video thumbnails"))
            .child(s::button("video-stats", "Show Video Cache Size", cx.listener(|this, _, _, cx| this.video_cache(false, cx))))
            .child(div().text_sm().child(self.video_stats.clone()))
            .child(s::button("clear-video-cache", "Clear Video Thumbnail Cache", cx.listener(|_, _, window, cx| {
                let view = cx.entity();
                confirm_dialog(window, cx, "Clear video cache", "Delete all cached video thumbnails? Pichouse keeps the video files and metadata.".into(), "Clear", Rc::new(move |_, cx| {
                    view.update(cx, |this, cx| this.video_cache(true, cx));
                }));
            })))
            .child(s::section("Maintenance"));
        let this = cx.entity();
        p.child(s::button(
            "clear-cache",
            "Clear Photo Thumbnail Cache",
            cx.listener(move |_, _, window, cx| {
                let this = this.clone();
                confirm_dialog(
                    window,
                    cx,
                    "Clear cache",
                    "Delete all cached photo thumbnails? Pichouse keeps video thumbnails.".into(),
                    "Clear",
                    Rc::new(move |_, cx| {
                        this.update(cx, |this, cx| this.clear_cache(cx));
                    }),
                );
            }),
        ))
        .child(s::button(
            "cleanup-missing",
            "Clean Up Missing Photos",
            cx.listener(|this, _, _, cx| this.cleanup_missing(cx)),
        ))
        .child(s::button(
            "empty-albums",
            "Remove Empty Albums…",
            cx.listener(|this, _, window, cx| this.remove_empty_albums(window, cx)),
        ))
        .child(s::button(
            "recount-faces",
            "Recount Unassigned Faces",
            cx.listener(|this, _, _, cx| this.recount_faces(cx)),
        ))
    }
}
