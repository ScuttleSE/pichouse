//! Settings pane: Faces.

use std::sync::Arc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::face::cluster::{DEFAULT_AGREEMENT, DEFAULT_COSINE_THRESHOLD};
use pichouse::face::models::{self, ModelEntry, ModelKind};
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

pub struct FacesPane {
    shared: Arc<Shared>,
    enabled: bool,
    autoscan: bool,
    show_ignored: bool,
    embeds: Vec<ModelEntry>,
    embed_id: String,
    stored_embed_id: String,
    threshold: Entity<InputState>,
    agreement: Entity<InputState>,
    confirm_delete: bool,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for FacesPane {}

impl FacesPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (threshold, sub1) = s::bound_input(
            &shared,
            prefs::KEY_FACE_CLUSTER_THRESHOLD,
            &DEFAULT_COSINE_THRESHOLD.to_string(),
            |t| t.trim().parse::<f32>().ok().map(|v| format!("{:.2}", v.clamp(0.30, 0.70))),
            None,
            window,
            cx,
        );

        // The DB holds the agreement as a fraction. The field shows a percent.
        let frac: f32 = s::get_num(&shared, prefs::KEY_FACE_CLUSTER_AGREEMENT, DEFAULT_AGREEMENT);
        let pct = (frac.clamp(0.0, 1.0) * 100.0).round() as i64;
        let agreement = cx.new(|cx| InputState::new(window, cx).default_value(pct.to_string()));
        let sh = shared.clone();
        let sub2 = cx.subscribe_in(
            &agreement,
            window,
            move |_, state, e: &InputEvent, window, cx| {
                if !matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    return;
                }
                let text = state.read(cx).value().to_string();
                let cur: f32 = s::get_num(&sh, prefs::KEY_FACE_CLUSTER_AGREEMENT, DEFAULT_AGREEMENT);
                match text.trim().parse::<i64>() {
                    Ok(p) => {
                        let p = p.clamp(0, 100);
                        let v = p as f32 / 100.0;
                        if (v - cur).abs() > f32::EPSILON {
                            s::set_str(&sh, prefs::KEY_FACE_CLUSTER_AGREEMENT, &format!("{v:.2}"));
                        }
                        if p.to_string() != text {
                            state.update(cx, |s, cx| s.set_value(p.to_string(), window, cx));
                        }
                    }
                    Err(_) => {
                        let old = (cur.clamp(0.0, 1.0) * 100.0).round() as i64;
                        state.update(cx, |s, cx| s.set_value(old.to_string(), window, cx));
                    }
                }
            },
        );

        let embeds: Vec<ModelEntry> = models::catalog()
            .into_iter()
            .filter(|e| e.kind == ModelKind::Embedding)
            .collect();
        let embed_id = s::get_str(&shared, prefs::KEY_FACE_EMBEDDING_ID, models::DEFAULT_EMBEDDING_ID);
        FacesPane {
            enabled: s::get_bool(&shared, prefs::KEY_FACE_ENABLED, false),
            autoscan: s::get_bool(&shared, prefs::KEY_FACE_AUTOSCAN, false),
            show_ignored: s::get_bool(&shared, prefs::KEY_SIDEBAR_SHOW_IGNORED, false),
            embeds,
            stored_embed_id: embed_id.clone(),
            embed_id,
            shared,
            threshold,
            agreement,
            confirm_delete: false,
            _subs: vec![sub1, sub2],
        }
    }

    fn delete_all(&mut self, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    lib.delete_all_face_data().map_err(|e| e.to_string())?;
                    if let Err(e) = pichouse::db::remove_face_thumbs_database() {
                        log::warn!("remove face thumbs db: {e}");
                    }
                    Ok::<(), String>(())
                })
                .await;
            let msg = match res {
                Ok(()) => "All detected faces, people, and groupings were removed.".to_string(),
                Err(e) => format!("Cannot delete face data: {e}"),
            };
            let _ = this.update(cx, |_, cx| cx.emit(SettingsEvent::Status(msg)));
        })
        .detach();
    }
}

impl Render for FacesPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut models_row = div().flex().flex_row().gap_1();
        for (i, e) in self.embeds.iter().enumerate() {
            let id = e.id.to_string();
            let on = id == self.embed_id;
            models_row = models_row.child(
                s::button(
                    ("embed", i),
                    e.label,
                    cx.listener(move |this, _, _, cx| {
                        this.embed_id = id.clone();
                        s::set_str(&this.shared, prefs::KEY_FACE_EMBEDDING_ID, &id);
                        cx.notify();
                    }),
                )
                .when(on, |d| d.bg(rgb(0x2f4f7f))),
            );
        }
        let cur = self.embeds.iter().find(|e| e.id == self.embed_id);
        let license = cur.map(|e| format!("License: {}", e.license)).unwrap_or_default();
        let warn = self.embed_id != self.stored_embed_id;

        s::pane()
            .child(s::hint(
                "Detect faces and group people. All processing stays on your machine. \
                 The models download on first use.",
            ))
            .child(s::checkbox(
                "face-enabled",
                "Enable face detection",
                self.enabled,
                cx.listener(|this, v: &bool, _, cx| {
                    this.enabled = *v;
                    s::set_bool(&this.shared, prefs::KEY_FACE_ENABLED, *v);
                    cx.notify();
                }),
            ))
            .child(s::checkbox(
                "face-autoscan",
                "Scan new photos automatically",
                self.autoscan,
                cx.listener(|this, v: &bool, _, cx| {
                    this.autoscan = *v;
                    s::set_bool(&this.shared, prefs::KEY_FACE_AUTOSCAN, *v);
                    cx.notify();
                }),
            ))
            .child(s::section("Models"))
            .child(s::row("Embedding model", models_row))
            .child(s::hint(license))
            .when(warn, |d| {
                d.child(s::hint(
                    "This model differs from the one your faces used. Download it, \
                     then run a full re-scan so all faces use the new model.",
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(s::button(
                        "face-download",
                        "Download models",
                        cx.listener(|_, _, _, cx| {
                            cx.emit(SettingsEvent::Status(
                                "Download models: not yet ported to GPUI".into(),
                            ))
                        }),
                    ))
                    .child(s::button(
                        "face-scan",
                        "Scan for faces now",
                        cx.listener(|_, _, _, cx| {
                            cx.emit(SettingsEvent::Status(
                                "Scan for faces: not yet ported to GPUI".into(),
                            ))
                        }),
                    )),
            )
            .child(s::section("Grouping"))
            .child(s::row("Match strictness (0.30 to 0.70)", s::field(&self.threshold, 80.0)))
            .child(s::hint(
                "Higher values make more, smaller groups. Lower values make fewer, \
                 larger groups that can mix people. Default: 0.45.",
            ))
            .child(s::row("Group member agreement (%)", s::field(&self.agreement, 80.0)))
            .child(s::hint(
                "The part of a group's sample faces that must also match a new face. \
                 Higher values stop one face from pulling a different person into a \
                 group. Zero turns the check off. Default: 50.",
            ))
            .child(s::button(
                "face-regroup",
                "Regroup now",
                cx.listener(|_, _, _, cx| {
                    cx.emit(SettingsEvent::Status("Regroup now: not yet ported to GPUI".into()))
                }),
            ))
            .child(s::checkbox(
                "face-show-ignored",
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
                "Manage and name people in the People section of the Library sidebar.",
            ))
            .child(s::section("Privacy"))
            .child(
                s::button(
                    "face-delete",
                    if self.confirm_delete {
                        "Click again: delete every face, person, and grouping"
                    } else {
                        "Delete all face data"
                    },
                    cx.listener(|this, _, _, cx| {
                        if this.confirm_delete {
                            this.confirm_delete = false;
                            this.delete_all(cx);
                        } else {
                            this.confirm_delete = true;
                        }
                        cx.notify();
                    }),
                )
                .when(self.confirm_delete, |d| d.bg(rgb(0x7f2f2f))),
            )
    }
}
