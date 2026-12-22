//! Character dialogs: name a stylised face cluster or merge it into an
//! existing character. The Characters view drives these. Every dialog loads
//! its data and writes the DB off the UI thread. The callers must reload the
//! sidebar in their callbacks, because the GTK `sidebar.reload_deferred` call
//! is not part of these dialogs.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::{Library, RECENT_CHARACTERS_KEY};
use pichouse::model::Character;

use crate::thumbs::to_render_image;
use crate::Shared;

type Job = Box<dyn FnOnce(&Library) -> Result<(), String> + Send>;
type Done = Rc<dyn Fn(&mut Window, &mut App)>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn name_style_faces_job(face_ids: Vec<i64>, name: String) -> Job {
    Box::new(move |lib| {
        let cid = lib.create_character(&name).map_err(err)?;
        assign_style_faces(lib, &face_ids, cid)
    })
}

/// Assign the faces, then set a cover from the first face when the character
/// has none. The caller passes the faces best first.
fn assign_style_faces(lib: &Library, face_ids: &[i64], cid: i64) -> Result<(), String> {
    for &fid in face_ids {
        lib.set_style_face_character(fid, cid).map_err(err)?;
    }
    if let Some(&first) = face_ids.first() {
        let _ = lib.set_character_cover_if_unset(cid, first);
    }
    Ok(())
}

fn assign_cluster(lib: &Library, cluster_id: i64, cid: i64) -> Result<(), String> {
    let faces = lib.unassigned_style_faces_in_cluster(cluster_id).map_err(err)?;
    let ids: Vec<i64> = faces.iter().map(|f| f.id).collect();
    assign_style_faces(lib, &ids, cid)
}

/// Run a DB job on the background thread. `then` runs on success.
fn run_job(
    lib: Arc<Library>,
    job: Job,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let bg = cx.background_executor().clone();
    window
        .spawn(cx, async move |acx| {
            let r = bg.spawn(async move { job(&lib) }).await;
            let _ = acx.update(|window, cx| match r {
                Ok(()) => then(window, cx),
                Err(e) => window.push_notification(Notification::error(e), cx),
            });
        })
        .detach();
}

/// The characters, and the id of the most recent one.
fn load_characters(lib: &Library) -> (Vec<Character>, Option<i64>) {
    let chars: Vec<Character> = lib
        .characters()
        .unwrap_or_default()
        .into_iter()
        .map(|(c, _)| c)
        .collect();
    (chars, lib.recent_ids(RECENT_CHARACTERS_KEY).first().copied())
}

/// A scrollable single-choice list. It replaces the GTK drop-down.
struct Chooser {
    uid: i64,
    chars: Vec<Character>,
    sel: usize,
    max_h: f32,
}

impl Chooser {
    fn new(uid: i64, chars: Vec<Character>, preselect: Option<i64>, max_h: f32) -> Self {
        let sel = preselect
            .and_then(|id| chars.iter().position(|c| c.id == id))
            .unwrap_or(0);
        Self { uid, chars, sel, max_h }
    }

    fn selected(&self) -> Option<&Character> {
        self.chars.get(self.sel)
    }
}

impl Render for Chooser {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.chars.iter().enumerate().map(|(i, c)| {
            div()
                .id(("char-row", self.uid as usize * 4096 + i))
                .px_2()
                .py_1()
                .text_sm()
                .text_color(rgb(0xdddddd))
                .cursor_pointer()
                .bg(if i == self.sel { rgb(0x2f4f7f) } else { rgb(0x202024) })
                .hover(|s| s.bg(rgb(0x2c2c33)))
                .child(c.name.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sel = i;
                    cx.notify();
                }))
        });
        div()
            .id(("char-list", self.uid as usize))
            .max_h(px(self.max_h))
            .overflow_y_scroll()
            .border_1()
            .border_color(rgb(0x303036))
            .rounded_md()
            .children(rows)
    }
}

fn label(text: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(0xdddddd)).child(text.into())
}

fn cancel_footer() -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .justify_end()
        .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
}

/// Make a name input. Enter runs `create`.
fn name_input(window: &mut Window, cx: &mut App, create: Done) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Character name"));
    let handle = window.window_handle();
    cx.subscribe(&input, move |_, ev: &InputEvent, cx| {
        if matches!(ev, InputEvent::PressEnter { .. }) {
            let create = create.clone();
            let _ = handle.update(cx, move |_, window, cx| create(window, cx));
        }
    })
    .detach();
    input
}

/// The description of a dialog with a "new character" part and a
/// "pick existing" part.
struct Spec {
    title: &'static str,
    new_text: String,
    pick_text: &'static str,
    pick_btn: &'static str,
    remove: Option<(String, Rc<dyn Fn() -> Job>)>,
    new_job: Rc<dyn Fn(String) -> Job>,
    pick_job: Rc<dyn Fn(i64) -> Job>,
    on_done: Done,
}

fn open_pick(
    shared: Arc<Shared>,
    spec: Spec,
    chars: Vec<Character>,
    pre: Option<i64>,
    window: &mut Window,
    cx: &mut App,
) {
    let has_chars = !chars.is_empty();
    let chooser = cx.new(|_| Chooser::new(0, chars, pre, 200.0));
    let spec = Rc::new(spec);
    let input_cell: Rc<std::cell::RefCell<Option<Entity<InputState>>>> = Default::default();
    let create: Done = {
        let shared = shared.clone();
        let spec = spec.clone();
        let input_cell = input_cell.clone();
        Rc::new(move |window, cx| {
            let Some(input) = input_cell.borrow().clone() else { return };
            let name = input.read(cx).value().trim().to_string();
            if name.is_empty() {
                return;
            }
            let on_done = spec.on_done.clone();
            run_job(shared.lib.clone(), (spec.new_job)(name), window, cx, move |window, cx| {
                on_done(window, cx);
                window.close_dialog(cx);
            });
        })
    };
    let input = name_input(window, cx, create.clone());
    *input_cell.borrow_mut() = Some(input.clone());
    let first = std::cell::Cell::new(true);

    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let mut body = div().flex().flex_col().gap_2().py_2();
        if let Some((text, job)) = spec.remove.clone() {
            let shared = shared.clone();
            let on_done = spec.on_done.clone();
            body = body.child(
                Button::new("remove").danger().label(text).on_click(move |_, window, cx| {
                    let on_done = on_done.clone();
                    run_job(shared.lib.clone(), job(), window, cx, move |window, cx| {
                        on_done(window, cx);
                        window.close_dialog(cx);
                    });
                }),
            );
        }
        if has_chars && spec.remove.is_some() {
            body = body.child(div().h(px(1.0)).bg(rgb(0x303036)));
        }
        if has_chars && spec.pick_text.starts_with("Assign to an") {
            body = body.child(pick_part(&shared, &spec, &chooser));
            body = body.child(div().h(px(1.0)).bg(rgb(0x303036)));
        }
        body = body.child(label(spec.new_text.clone())).child(
            div()
                .flex()
                .flex_row()
                .gap_2()
                .child(div().flex_1().child(Input::new(&input)))
                .child({
                    let create = create.clone();
                    Button::new("new").primary().label("New character").on_click(move |_, window, cx| {
                        create(window, cx)
                    })
                }),
        );
        if has_chars && !spec.pick_text.starts_with("Assign to an") {
            body = body.child(div().h(px(1.0)).bg(rgb(0x303036)));
            body = body.child(pick_part(&shared, &spec, &chooser));
        }
        dialog.title(spec.title).w(px(380.0)).child(body).footer(cancel_footer())
    });
}

fn pick_part(shared: &Arc<Shared>, spec: &Rc<Spec>, chooser: &Entity<Chooser>) -> Div {
    let shared = shared.clone();
    let spec = spec.clone();
    let chooser2 = chooser.clone();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(label(spec.pick_text))
        .child(chooser.clone())
        .child(Button::new("pick").primary().label(spec.pick_btn).on_click(move |_, window, cx| {
            let Some(id) = chooser2.read(cx).selected().map(|c| c.id) else { return };
            let on_done = spec.on_done.clone();
            run_job(shared.lib.clone(), (spec.pick_job)(id), window, cx, move |window, cx| {
                on_done(window, cx);
                window.close_dialog(cx);
            });
        }))
}

/// A dialog to assign one stylised face to a character, or to remove it from
/// its current character. Removing records a rejection so a re-scan never
/// re-attaches it there. Runs `on_done` on success.
pub fn assign_style_face_dialog(
    shared: Arc<Shared>,
    face_id: i64,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let on_done: Done = Rc::new(on_done);
    let lib = shared.lib.clone();
    let bg = cx.background_executor().clone();
    window
        .spawn(cx, async move |acx| {
            let (chars, _pre, current) = bg
                .spawn(async move {
                    let (c, p) = load_characters(&lib);
                    let cur = lib.style_face_by_id(face_id).ok().flatten().map(|f| f.character_id);
                    (c, p, cur)
                })
                .await;
            let _ = acx.update(|window, cx| {
                let remove = match current {
                    Some(cid) if cid != 0 => {
                        let name = chars.iter().find(|c| c.id == cid).map(|c| c.name.clone()).unwrap_or_default();
                        let job: Rc<dyn Fn() -> Job> = Rc::new(move || {
                            Box::new(move |lib: &Library| {
                                lib.reject_style_face_from_character(face_id, cid).map_err(err)
                            })
                        });
                        Some((format!("Not {name} — remove from this character"), job))
                    }
                    _ => None,
                };
                let spec = Spec {
                    title: "Assign Character",
                    new_text: "New character:".into(),
                    pick_text: "Assign to an existing character:",
                    pick_btn: "Assign",
                    remove,
                    new_job: Rc::new(move |name| {
                        Box::new(move |lib: &Library| {
                            let cid = lib.create_character(&name).map_err(err)?;
                            let _ = lib.set_style_face_character(face_id, cid);
                            let _ = lib.set_character_cover(cid, face_id);
                            Ok(())
                        })
                    }),
                    pick_job: Rc::new(move |cid| {
                        Box::new(move |lib: &Library| lib.set_style_face_character(face_id, cid).map_err(err))
                    }),
                    on_done,
                };
                // This dialog has no recent pre-select in the GTK source.
                open_pick(shared, spec, chars, None, window, cx);
            });
        })
        .detach();
}

/// A dialog to name a set of individually selected stylised faces as one new
/// character, or assign them to an existing character. `photo_count` only
/// sets the label text. `exclude_character_id` hides one character from the
/// list. Runs `on_done` on success.
pub fn assign_photos_to_character_dialog(
    shared: Arc<Shared>,
    face_ids: Vec<i64>,
    photo_count: usize,
    exclude_character_id: Option<i64>,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if face_ids.is_empty() {
        return;
    }
    let on_done: Done = Rc::new(on_done);
    let lib = shared.lib.clone();
    let bg = cx.background_executor().clone();
    window
        .spawn(cx, async move |acx| {
            let (mut chars, pre) = bg.spawn(async move { load_characters(&lib) }).await;
            chars.retain(|c| Some(c.id) != exclude_character_id);
            let _ = acx.update(|window, cx| {
                let new_text = if photo_count > 1 {
                    format!("Name these {photo_count} pictures as a new character:")
                } else {
                    "Name this picture as a new character:".to_string()
                };
                let ids = face_ids.clone();
                let ids2 = face_ids;
                let spec = Spec {
                    title: "Assign to Character",
                    new_text,
                    pick_text: "Or assign to an existing character:",
                    pick_btn: "Assign",
                    remove: None,
                    new_job: Rc::new(move |name| name_style_faces_job(ids.clone(), name)),
                    pick_job: Rc::new(move |cid| {
                        let ids = ids2.clone();
                        Box::new(move |lib: &Library| assign_style_faces(lib, &ids, cid))
                    }),
                    on_done,
                };
                open_pick(shared, spec, chars, pre, window, cx);
            });
        })
        .detach();
}

/// A dialog to name one or more unnamed style clusters as one new character,
/// or to merge them all into an existing character. Runs `on_done` on success.
pub fn name_style_clusters_dialog(
    shared: Arc<Shared>,
    cluster_ids: Vec<i64>,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if cluster_ids.is_empty() {
        return;
    }
    let on_done: Done = Rc::new(on_done);
    let lib = shared.lib.clone();
    let bg = cx.background_executor().clone();
    window
        .spawn(cx, async move |acx| {
            let (chars, pre) = bg.spawn(async move { load_characters(&lib) }).await;
            let _ = acx.update(|window, cx| {
                let new_text = if cluster_ids.len() > 1 {
                    format!("Name these {} groups as one new character:", cluster_ids.len())
                } else {
                    "Name this group as a new character:".to_string()
                };
                let ids = cluster_ids.clone();
                let ids2 = cluster_ids;
                let spec = Spec {
                    title: "Name Character",
                    new_text,
                    pick_text: "Or merge into an existing character:",
                    pick_btn: "Merge",
                    remove: None,
                    new_job: Rc::new(move |name| {
                        let ids = ids.clone();
                        Box::new(move |lib: &Library| {
                            let cid = lib.create_character(&name).map_err(err)?;
                            for &c in &ids {
                                assign_cluster(lib, c, cid)?;
                            }
                            Ok(())
                        })
                    }),
                    pick_job: Rc::new(move |cid| {
                        let ids = ids2.clone();
                        Box::new(move |lib: &Library| {
                            for &c in &ids {
                                assign_cluster(lib, c, cid)?;
                            }
                            Ok(())
                        })
                    }),
                    on_done,
                };
                open_pick(shared, spec, chars, pre, window, cx);
            });
        })
        .detach();
}

enum Status {
    Pending,
    Assigned(i64, String),
    Ignored,
}

enum Action {
    Existing(i64, String),
    New(String),
    Ignore,
}

/// One face card of the per-face dialog.
struct Card {
    shared: Arc<Shared>,
    face_id: i64,
    status: Status,
    image: Option<Arc<RenderImage>>,
    chooser: Option<Entity<Chooser>>,
    input: Entity<InputState>,
    on_assigned: Done,
}

/// The cached crop of a stylised face, or a fresh render that is cached.
fn load_crop(lib: &Library, face_id: i64) -> Option<Arc<RenderImage>> {
    let ft = pichouse::db::open_style_face_thumbs().ok();
    let cached = ft.as_ref().and_then(|ft| ft.get(face_id).ok().flatten());
    let jpeg = match cached {
        Some(j) => j,
        None => {
            let face = lib.style_face_by_id(face_id).ok().flatten()?;
            let photo = lib.photo_by_id(face.photo_id).ok().flatten()?;
            let j = pichouse::thumb::render_face_crop(
                std::path::Path::new(&photo.path),
                photo.orientation,
                (face.bbox_x, face.bbox_y, face.bbox_w, face.bbox_h),
                320,
            )
            .ok()?;
            if let Some(ft) = &ft {
                let _ = ft.put(face_id, &j);
            }
            j
        }
    };
    let rgba = image::load_from_memory(&jpeg).ok()?.into_rgba8();
    Some(to_render_image(rgba))
}

impl Card {
    fn start(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let face = self.face_id;
        let task = cx.background_executor().spawn(async move {
            match action {
                Action::Existing(cid, name) => lib
                    .set_style_face_character(face, cid)
                    .map(|_| (Some(cid), name))
                    .map_err(err),
                Action::New(name) => (|| {
                    let cid = lib.create_character(&name).map_err(err)?;
                    lib.set_style_face_character(face, cid).map_err(err)?;
                    let _ = lib.set_character_cover(cid, face);
                    Ok((Some(cid), name))
                })(),
                Action::Ignore => lib
                    .set_style_face_ignored(face)
                    .map(|_| (None, String::new()))
                    .map_err(err),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let r: Result<(Option<i64>, String), String> = task.await;
            let _ = this.update_in(cx, |this, window, cx| match r {
                Ok((cid, name)) => {
                    this.status = match cid {
                        Some(cid) => Status::Assigned(cid, name),
                        None => Status::Ignored,
                    };
                    cx.notify();
                    let f = this.on_assigned.clone();
                    f(window, cx);
                }
                Err(e) => window.push_notification(Notification::error(e), cx),
            });
        })
        .detach();
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.input.read(cx).value().trim().to_string();
        if !name.is_empty() {
            self.start(Action::New(name), window, cx);
        }
    }
}

impl Render for Card {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pic = match &self.image {
            Some(img_data) => img(img_data.clone())
                .size(px(110.0))
                .aspect_ratio(1.0)
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => div().size(px(110.0)).bg(rgb(0x2c2c33)).into_any_element(),
        };
        let mut card = div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap_2()
            .p_2()
            .w(px(170.0))
            .border_1()
            .border_color(rgb(0x303036))
            .rounded_md()
            .child(pic);
        match &self.status {
            Status::Assigned(_, name) => {
                card = card.child(label(format!("Assigned to {name}")));
            }
            Status::Ignored => card = card.child(label("Ignored")),
            Status::Pending => {
                let fid = self.face_id as usize;
                let mut controls = div().flex().flex_col().gap_2().w_full();
                if let Some(ch) = self.chooser.clone() {
                    controls = controls.child(ch.clone()).child(
                        Button::new(("assign", fid)).primary().label("Assign").on_click(cx.listener(
                            move |this, _, window, cx| {
                                let Some(c) = ch.read(cx).selected().cloned() else { return };
                                this.start(Action::Existing(c.id, c.name), window, cx);
                            },
                        )),
                    );
                }
                controls = controls
                    .child(Input::new(&self.input))
                    .child(Button::new(("new", fid)).label("New character").on_click(cx.listener(
                        |this, _, window, cx| this.create(window, cx),
                    )))
                    .child(Button::new(("ignore", fid)).label("Ignore").on_click(cx.listener(
                        |this, _, window, cx| this.start(Action::Ignore, window, cx),
                    )));
                card = card.child(controls);
            }
        }
        card
    }
}

/// A dialog to resolve every unidentified stylised face in one photo: one
/// card per face. Each card resolves on its own. `on_assigned` runs after each
/// successful per-face assignment. `on_closed` runs once, when the user
/// presses "Done", with the character each face ended up in (`None` for an
/// unresolved face), in the order of `face_ids`. `preselect` pre-selects the
/// character of each card by position. A press of "Done" first assigns the
/// selected character of every unresolved card.
///
/// The dialog closes only with the "Done" button. Escape and a click outside
/// do not close it, so `on_closed` always runs.
pub fn assign_style_faces_per_face_dialog(
    shared: Arc<Shared>,
    face_ids: Vec<i64>,
    preselect: Vec<Option<i64>>,
    on_assigned: impl Fn(&mut Window, &mut App) + 'static,
    on_closed: impl Fn(Vec<Option<i64>>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if face_ids.is_empty() {
        return;
    }
    let on_assigned: Done = Rc::new(on_assigned);
    let on_closed: Rc<dyn Fn(Vec<Option<i64>>, &mut Window, &mut App)> = Rc::new(on_closed);
    let lib = shared.lib.clone();
    let bg = cx.background_executor().clone();
    window
        .spawn(cx, async move |acx| {
            let (chars, _) = bg.spawn(async move { load_characters(&lib) }).await;
            let _ = acx.update(|window, cx| {
                open_per_face(shared, face_ids, preselect, chars, on_assigned, on_closed, window, cx);
            });
        })
        .detach();
}

#[allow(clippy::too_many_arguments)]
fn open_per_face(
    shared: Arc<Shared>,
    face_ids: Vec<i64>,
    preselect: Vec<Option<i64>>,
    chars: Vec<Character>,
    on_assigned: Done,
    on_closed: Rc<dyn Fn(Vec<Option<i64>>, &mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) {
    let n = face_ids.len();
    let mut cards: Vec<Entity<Card>> = Vec::with_capacity(n);
    for (i, &face_id) in face_ids.iter().enumerate() {
        let chooser = (!chars.is_empty()).then(|| {
            let pre = preselect.get(i).copied().flatten();
            let chars = chars.clone();
            cx.new(|_| Chooser::new(face_id, chars, pre, 130.0))
        });
        let card_cell: Rc<std::cell::RefCell<Option<Entity<Card>>>> = Default::default();
        let create: Done = {
            let card_cell = card_cell.clone();
            Rc::new(move |window, cx| {
                if let Some(card) = card_cell.borrow().clone() {
                    card.update(cx, |c, cx| c.create(window, cx));
                }
            })
        };
        let input = name_input(window, cx, create);
        let card = cx.new(|cx| {
            let lib = shared.lib.clone();
            let bg = cx.background_executor().clone();
            cx.spawn(async move |this, cx| {
                let img_data = bg.spawn(async move { load_crop(&lib, face_id) }).await;
                let _ = this.update(cx, |this: &mut Card, cx| {
                    this.image = img_data;
                    cx.notify();
                });
            })
            .detach();
            Card {
                shared: shared.clone(),
                face_id,
                status: Status::Pending,
                image: None,
                chooser,
                input,
                on_assigned: on_assigned.clone(),
            }
        });
        *card_cell.borrow_mut() = Some(card.clone());
        cards.push(card);
    }

    let text = if n > 1 {
        format!("{n} unidentified faces in this photo — assign each:")
    } else {
        "1 unidentified face in this photo:".to_string()
    };
    let cards = Rc::new(cards);
    window.open_dialog(cx, move |dialog, _window, cx| {
        let mut body = div().flex().flex_col().gap_2().py_2().child(label(text.clone())).child(
            div()
                .id("per-face-cards")
                .flex()
                .flex_row()
                .gap_3()
                .overflow_x_scroll()
                .children(cards.iter().cloned()),
        );
        if n == 2 {
            let c0 = cards[0].read(cx).chooser.clone();
            let c1 = cards[1].read(cx).chooser.clone();
            if let (Some(c0), Some(c1)) = (c0, c1) {
                body = body.child(div().flex().flex_row().child(
                    Button::new("swap").label("Swap").on_click(move |_, _, cx| {
                        let a = c0.read(cx).sel;
                        let b = c1.read(cx).sel;
                        c0.update(cx, |c, cx| {
                            c.sel = b;
                            cx.notify();
                        });
                        c1.update(cx, |c, cx| {
                            c.sel = a;
                            cx.notify();
                        });
                    }),
                ));
            }
        }
        let done = {
            let cards = cards.clone();
            let shared = shared.clone();
            let on_assigned = on_assigned.clone();
            let on_closed = on_closed.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                finish(&shared, &cards, &on_assigned, &on_closed, window, cx)
            }
        };
        dialog
            .title("Assign to Character")
            .w(px(540.0))
            .close_button(false)
            .overlay_closable(false)
            .keyboard(false)
            .child(body)
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .child(Button::new("done").primary().label("Done").on_click(done)),
            )
    });
}

/// Assign the selected character of each unresolved card, then close.
fn finish(
    shared: &Arc<Shared>,
    cards: &Rc<Vec<Entity<Card>>>,
    on_assigned: &Done,
    on_closed: &Rc<dyn Fn(Vec<Option<i64>>, &mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut todo: Vec<(usize, i64, i64)> = Vec::new();
    for (i, card) in cards.iter().enumerate() {
        let c = card.read(cx);
        if !matches!(c.status, Status::Pending) {
            continue;
        }
        if let Some(sel) = c.chooser.as_ref().and_then(|ch| ch.read(cx).selected().cloned()) {
            todo.push((i, c.face_id, sel.id));
        }
    }
    let lib = shared.lib.clone();
    let bg = cx.background_executor().clone();
    let cards = cards.clone();
    let on_assigned = on_assigned.clone();
    let on_closed = on_closed.clone();
    window
        .spawn(cx, async move |acx| {
            let results = bg
                .spawn(async move {
                    todo.into_iter()
                        .map(|(i, face, cid)| (i, cid, lib.set_style_face_character(face, cid).map_err(err)))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = acx.update(|window, cx| {
                for (i, cid, r) in results {
                    match r {
                        Ok(()) => {
                            cards[i].update(cx, |c, _| c.status = Status::Assigned(cid, String::new()));
                            on_assigned(window, cx);
                        }
                        Err(e) => window.push_notification(Notification::error(e), cx),
                    }
                }
                let resolved: Vec<Option<i64>> = cards
                    .iter()
                    .map(|c| match c.read(cx).status {
                        Status::Assigned(cid, _) => Some(cid),
                        _ => None,
                    })
                    .collect();
                for card in cards.iter() {
                    if let Some(image) = card.update(cx, |c, _| c.image.take()) {
                        cx.drop_image(image, Some(window));
                    }
                }
                window.close_dialog(cx);
                on_closed(resolved, window, cx);
            });
        })
        .detach();
}
