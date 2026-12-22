//! Settings pane: Characters (stylised face detection and grouping).

use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;
use pichouse::styleface::cluster::{
    DEFAULT_EPSILON, DEFAULT_MAX_DIST, DEFAULT_MIN_CLUSTER_SIZE, DEFAULT_MIN_SAMPLES,
};
use pichouse::styleface::models::{self, ModelEntry, ModelKind};

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct CharactersPane {
    shared: Arc<Shared>,
    enabled: bool,
    autoscan: bool,
    show_ignored: bool,
    detectors: Vec<ModelEntry>,
    embedders: Vec<ModelEntry>,
    detector_id: String,
    embedding_id: String,
    max_dist: Entity<InputState>,
    epsilon: Entity<InputState>,
    min_samples: Entity<InputState>,
    min_size: Entity<InputState>,
    confirm_delete: bool,
    confirm_full: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for CharactersPane {}

/// A `check` for `bound_input`: a decimal number in `lo..=hi`, with 2 digits.
fn float_range(lo: f32, hi: f32) -> impl Fn(&str) -> Option<String> {
    move |t| t.trim().parse::<f32>().ok().map(|v| format!("{:.2}", v.clamp(lo, hi)))
}

impl CharactersPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let catalog = models::catalog();
        let detectors: Vec<ModelEntry> =
            catalog.iter().filter(|e| e.kind == ModelKind::Detector).cloned().collect();
        let embedders: Vec<ModelEntry> =
            catalog.iter().filter(|e| e.kind == ModelKind::Embedding).cloned().collect();
        let mut subs = Vec::new();
        let (max_dist, a) = s::bound_input(
            &shared,
            prefs::KEY_STYLEFACE_CLUSTER_MAX_DIST,
            &format!("{DEFAULT_MAX_DIST:.2}"),
            float_range(0.05, 0.30),
            None,
            window,
            cx,
        );
        let (epsilon, b) = s::bound_input(
            &shared,
            prefs::KEY_STYLEFACE_CLUSTER_EPSILON,
            &format!("{DEFAULT_EPSILON:.2}"),
            float_range(0.0, 0.50),
            None,
            window,
            cx,
        );
        let (min_samples, c) = s::bound_input(
            &shared,
            prefs::KEY_STYLEFACE_MIN_SAMPLES,
            &DEFAULT_MIN_SAMPLES.to_string(),
            s::int_range(1, 10),
            None,
            window,
            cx,
        );
        let (min_size, d) = s::bound_input(
            &shared,
            prefs::KEY_STYLEFACE_MIN_CLUSTER_SIZE,
            &DEFAULT_MIN_CLUSTER_SIZE.to_string(),
            s::int_range(2, 50),
            None,
            window,
            cx,
        );
        subs.extend([a, b, c, d]);
        CharactersPane {
            enabled: s::get_bool(&shared, prefs::KEY_STYLEFACE_ENABLED, false),
            autoscan: s::get_bool(&shared, prefs::KEY_STYLEFACE_AUTOSCAN, false),
            show_ignored: s::get_bool(&shared, prefs::KEY_SIDEBAR_SHOW_IGNORED, false),
            detector_id: s::get_str(
                &shared,
                prefs::KEY_STYLEFACE_DETECTOR_ID,
                models::DEFAULT_DETECTOR_ID,
            ),
            embedding_id: s::get_str(
                &shared,
                prefs::KEY_STYLEFACE_EMBEDDING_ID,
                models::DEFAULT_EMBEDDING_ID,
            ),
            detectors,
            embedders,
            max_dist,
            epsilon,
            min_samples,
            min_size,
            confirm_delete: false,
            confirm_full: false,
            shared,
            _subs: subs,
        }
    }

    fn model_row(
        &self,
        label: &'static str,
        entries: &[ModelEntry],
        current: &str,
        detector: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut buttons = div().flex().flex_row().gap_1();
        for (i, e) in entries.iter().enumerate() {
            let id = e.id;
            let on = id == current;
            buttons = buttons.child(
                s::button((if detector { "det" } else { "emb" }, i), e.label, cx.listener(
                    move |this, _, _, cx| {
                        if detector {
                            this.detector_id = id.to_string();
                            s::set_str(&this.shared, prefs::KEY_STYLEFACE_DETECTOR_ID, id);
                        } else {
                            this.embedding_id = id.to_string();
                            s::set_str(&this.shared, prefs::KEY_STYLEFACE_EMBEDDING_ID, id);
                        }
                        cx.notify();
                    },
                ))
                .when(on, |d| d.bg(rgb(0x2f4f7f))),
            );
        }
        s::row(label, buttons)
    }
}

impl Render for CharactersPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let det = self.model_row(
            "Detector model",
            &self.detectors.clone(),
            &self.detector_id.clone(),
            true,
            cx,
        );
        let emb = self.model_row(
            "Embedding model",
            &self.embedders.clone(),
            &self.embedding_id.clone(),
            false,
            cx,
        );
        let status_btn = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            s::button(
                id,
                label,
                cx.listener(move |_, _, _, cx| {
                    use crate::settings::FaceJob;
                    let job = match id {
                        "sf-download" => FaceJob::StyleDownload,
                        "sf-scan" => FaceJob::StyleScan,
                        _ => FaceJob::StyleRegroup,
                    };
                    cx.emit(SettingsEvent::FaceJob(job))
                }),
            )
        };
        let delete_label = if self.confirm_delete {
            "Click again to delete all stylised face data"
        } else {
            "Delete all stylised face data"
        };
        s::pane()
            .child(s::hint(
                "Detect stylised faces in anime, cartoon, and furry art, and group them by \
                 character. All processing stays on your machine. The models download on \
                 first use (about 100 MB).",
            ))
            .child(s::checkbox(
                "sf-enabled",
                "Enable stylised face detection",
                self.enabled,
                cx.listener(|this, v: &bool, _, cx| {
                    this.enabled = *v;
                    s::set_bool(&this.shared, prefs::KEY_STYLEFACE_ENABLED, *v);
                    cx.notify();
                }),
            ))
            .child(s::checkbox(
                "sf-autoscan",
                "Scan new photos automatically",
                self.autoscan,
                cx.listener(|this, v: &bool, _, cx| {
                    this.autoscan = *v;
                    s::set_bool(&this.shared, prefs::KEY_STYLEFACE_AUTOSCAN, *v);
                    cx.notify();
                }),
            ))
            .child(det)
            .child(emb)
            .child(s::hint(
                "Changing a model needs a full re-scan so all faces use the new model.",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(status_btn("sf-download", "Download models", cx))
                    .child(status_btn("sf-scan", "Scan for stylised faces now", cx)),
            )
            .child(s::section("Grouping"))
            .child(s::row("Match strictness (0.05 to 0.30)", s::field(&self.max_dist, 80.0)))
            .child(s::hint(
                "The largest distance from a face to its group centre. Lower values make more, \
                 smaller groups and more unclear faces. Higher values make larger groups that \
                 can mix characters. Default: 0.15.",
            ))
            .child(s::row("Group merging, epsilon (0 to 0.50)", s::field(&self.epsilon, 80.0)))
            .child(s::hint(
                "Higher values merge near groups into fewer, larger groups. Zero makes the \
                 smallest groups. Default: 0.00.",
            ))
            .child(s::row("Minimum samples (1 to 10)", s::field(&self.min_samples, 80.0)))
            .child(s::hint(
                "Higher values stop chains of similar faces from linking two characters into \
                 one group. Default: 3.",
            ))
            .child(s::row("Minimum group size (2 to 50)", s::field(&self.min_size, 80.0)))
            .child(s::hint(
                "Higher values make fewer small groups. Faces in a smaller group go to \
                 Unclear. Default: 2.",
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(status_btn("sf-regroup", "Regroup now", cx))
                    .child(s::button(
                        "sf-full",
                        if self.confirm_full {
                            "Click again to run a full regroup (can take hours)"
                        } else {
                            "Full regroup…"
                        },
                        cx.listener(|this, _, _, cx| {
                            if !this.confirm_full {
                                this.confirm_full = true;
                                cx.notify();
                                return;
                            }
                            this.confirm_full = false;
                            cx.notify();
                            cx.emit(SettingsEvent::FaceJob(crate::settings::FaceJob::StyleFullRegroup))
                        }),
                    )),
            )
            .child(s::checkbox(
                "sf-show-ignored",
                "Show ignored faces in the sidebar",
                self.show_ignored,
                cx.listener(|this, v: &bool, _, cx| {
                    this.show_ignored = *v;
                    s::set_bool(&this.shared, prefs::KEY_SIDEBAR_SHOW_IGNORED, *v);
                    cx.emit(SettingsEvent::LibraryChanged);
                    cx.notify();
                }),
            ))
            .child(s::hint(
                "Manage and name characters in the Characters section of the Library sidebar.",
            ))
            .child(s::section("Reset"))
            .child(
                s::button(
                    "sf-delete",
                    delete_label,
                    cx.listener(|this, _, _, cx| {
                        if !this.confirm_delete {
                            this.confirm_delete = true;
                            cx.notify();
                            return;
                        }
                        this.confirm_delete = false;
                        cx.notify();
                        let lib = this.shared.lib.clone();
                        let work = cx.background_executor().spawn(async move {
                            lib.delete_all_style_face_data().map_err(|e| e.to_string())?;
                            if let Err(e) = pichouse::db::remove_style_face_thumbs_database() {
                                log::warn!("remove style face thumbs db: {e}");
                            }
                            Ok::<(), String>(())
                        });
                        cx.spawn(async move |this, cx| {
                            let msg = match work.await {
                                Ok(()) => "All stylised face data deleted".to_string(),
                                Err(e) => format!("Delete stylised face data failed: {e}"),
                            };
                            this.update(cx, |_, cx| {
                                cx.emit(SettingsEvent::LibraryChanged);
                                cx.emit(SettingsEvent::Status(msg));
                            })
                            .ok();
                        })
                        .detach();
                    }),
                )
                .text_color(rgb(0xe06060)),
            )
    }
}
