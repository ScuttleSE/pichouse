//! People dialogs: name a face cluster, assign one face, or merge into a
//! person. The Faces view drives these.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::{FaceThumbs, Library, RECENT_PERSONS_KEY};
use pichouse::model::Person;

type Done = Rc<dyn Fn(&mut Window, &mut App)>;

fn error(window: &mut Window, cx: &mut App, msg: String) {
    window.push_notification(Notification::error(msg), cx);
}

/// Run DB work off the UI thread. On success, run `then` and close the top
/// dialog. On failure, show the error and keep the dialog open.
fn run_bg(
    window: &mut Window,
    cx: &mut App,
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
    then: impl Fn(&mut Window, &mut App) + 'static,
) {
    let task = cx.background_executor().spawn(async move { work() });
    window
        .spawn(cx, async move |cx| {
            let r = task.await;
            let _ = cx.update(|window, cx| match r {
                Ok(()) => {
                    then(window, cx);
                    window.close_dialog(cx);
                }
                Err(e) => error(window, cx, e),
            });
        })
        .detach();
}

fn assign_cluster_to_person(lib: &Library, cluster_id: i64, person_id: i64) -> Result<(), String> {
    let faces = lib.unassigned_faces_in_cluster(cluster_id).map_err(|e| e.to_string())?;
    for f in &faces {
        lib.set_face_person(f.id, person_id).map_err(|e| e.to_string())?;
    }
    // A merge must not replace a cover the user chose.
    if let Some(first) = faces.first() {
        let _ = lib.set_person_cover_if_unset(person_id, first.id);
    }
    Ok(())
}

fn name_clusters(lib: &Library, cluster_ids: &[i64], name: &str) -> Result<(), String> {
    let person_id = lib.create_person(name).map_err(|e| e.to_string())?;
    for &c in cluster_ids {
        assign_cluster_to_person(lib, c, person_id)?;
    }
    Ok(())
}

fn assign_faces_to_person(lib: &Library, face_ids: &[i64], person_id: i64) -> Result<(), String> {
    for &fid in face_ids {
        lib.set_face_person(fid, person_id).map_err(|e| e.to_string())?;
    }
    if let Some(&first) = face_ids.first() {
        let _ = lib.set_person_cover_if_unset(person_id, first);
    }
    Ok(())
}

fn people_list(lib: &Library) -> Vec<Person> {
    lib.persons().unwrap_or_default().into_iter().map(|(p, _)| p).collect()
}

/// A list of person names with one selected row.
struct Picker {
    names: Vec<String>,
    selected: Option<usize>,
    base: usize,
    max_height: f32,
}

impl Picker {
    fn new(people: &[Person], selected: Option<usize>, base: usize, max_height: f32) -> Self {
        Picker { names: people.iter().map(|p| p.name.clone()).collect(), selected, base, max_height }
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id(("people-list", self.base))
            .max_h(px(self.max_height))
            .overflow_y_scroll()
            .border_1()
            .border_color(rgb(0x303036))
            .rounded_sm()
            .bg(rgb(0x202024));
        for (i, name) in self.names.iter().enumerate() {
            let on = self.selected == Some(i);
            list = list.child(
                div()
                    .id(("person", self.base + i))
                    .px_2()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!on, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = Some(i);
                        cx.notify();
                    }))
                    .child(name.clone()),
            );
        }
        list
    }
}

fn label(text: impl Into<SharedString>) -> Div {
    div().text_sm().text_color(rgb(0xdddddd)).child(text.into())
}

fn cancel_button() -> Button {
    Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx))
}

fn footer() -> Div {
    div().flex().flex_row().justify_end().gap_2()
}

/// Make an input whose Enter key runs `submit` with the trimmed text.
fn name_input(window: &mut Window, cx: &mut App, submit: Rc<dyn Fn(String, &mut Window, &mut App)>) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Person name"));
    let handle = window.window_handle();
    cx.subscribe(&input, move |input, ev: &InputEvent, cx| {
        if matches!(ev, InputEvent::PressEnter { .. }) {
            let name = input.read(cx).value().trim().to_string();
            if !name.is_empty() {
                let submit = submit.clone();
                let _ = handle.update(cx, |_, window, cx| submit(name, window, cx));
            }
        }
    })
    .detach();
    input
}

struct SimpleCfg {
    title: &'static str,
    width: f32,
    new_label: String,
    existing_label: &'static str,
    assign_label: &'static str,
    people: Vec<Person>,
    preselect: Option<usize>,
    /// Optional "remove from this person" button: label and action.
    remove: Option<(String, Done)>,
    on_new: Rc<dyn Fn(String, &mut Window, &mut App)>,
    on_pick: Rc<dyn Fn(i64, &mut Window, &mut App)>,
}

fn simple_dialog(window: &mut Window, cx: &mut App, cfg: SimpleCfg) {
    let SimpleCfg { title, width, new_label, existing_label, assign_label, people, preselect, remove, on_new, on_pick } =
        cfg;
    let input = name_input(window, cx, on_new.clone());
    let picker = (!people.is_empty()).then(|| cx.new(|_| Picker::new(&people, Some(preselect.unwrap_or(0)), 0, 200.0)));
    let people = Rc::new(people);
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let mut body = div().flex().flex_col().gap_2().py_2();
        if let Some((text, action)) = &remove {
            let action = action.clone();
            body = body.child(
                Button::new("remove").danger().label(text.clone()).on_click(move |_, window, cx| action(window, cx)),
            );
        }
        body = body.child(label(new_label.clone())).child(Input::new(&input));
        if let Some(p) = &picker {
            body = body.child(label(existing_label)).child(p.clone());
        }
        let mut foot = footer().child(cancel_button());
        {
            let input = input.clone();
            let on_new = on_new.clone();
            foot = foot.child(Button::new("new").label("New person").on_click(move |_, window, cx| {
                let name = input.read(cx).value().trim().to_string();
                if !name.is_empty() {
                    on_new(name, window, cx);
                }
            }));
        }
        if let Some(p) = &picker {
            let p = p.clone();
            let people = people.clone();
            let on_pick = on_pick.clone();
            foot = foot.child(Button::new("assign").primary().label(assign_label).on_click(move |_, window, cx| {
                if let Some(person) = p.read(cx).selected.and_then(|i| people.get(i)) {
                    on_pick(person.id, window, cx);
                } else {
                    window.close_dialog(cx);
                }
            }));
        }
        dialog.title(title).w(px(width)).child(body).footer(foot)
    });
}

/// A dialog to assign a list of faces to a new person or to an existing
/// person. The album grid uses it for photos with exactly one face.
/// `photo_count` is for the label text only. `on_done` runs after a change.
pub fn assign_photos_to_person_dialog(
    shared: Arc<crate::Shared>,
    face_ids: Vec<i64>,
    photo_count: usize,
    exclude_person_id: Option<i64>,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if face_ids.is_empty() {
        return;
    }
    let people: Vec<Person> = people_list(&shared.lib).into_iter().filter(|p| Some(p.id) != exclude_person_id).collect();
    // Pre-select the person from the last assignment, if it still exists.
    let preselect = shared
        .lib
        .recent_ids(RECENT_PERSONS_KEY)
        .first()
        .and_then(|&last| people.iter().position(|p| p.id == last));
    let new_label = if photo_count > 1 {
        format!("Name these {photo_count} pictures as a new person:")
    } else {
        "Name this picture as a new person:".to_string()
    };
    let on_done: Done = Rc::new(on_done);
    let face_ids = Arc::new(face_ids);
    let on_new = {
        let shared = shared.clone();
        let face_ids = face_ids.clone();
        let on_done = on_done.clone();
        Rc::new(move |name: String, window: &mut Window, cx: &mut App| {
            let (shared, face_ids, on_done) = (shared.clone(), face_ids.clone(), on_done.clone());
            run_bg(
                window,
                cx,
                move || {
                    let pid = shared.lib.create_person(&name).map_err(|e| e.to_string())?;
                    assign_faces_to_person(&shared.lib, &face_ids, pid)
                },
                move |w, c| on_done(w, c),
            );
        }) as Rc<dyn Fn(String, &mut Window, &mut App)>
    };
    let on_pick = {
        let shared = shared.clone();
        let on_done = on_done.clone();
        Rc::new(move |pid: i64, window: &mut Window, cx: &mut App| {
            let (shared, face_ids, on_done) = (shared.clone(), face_ids.clone(), on_done.clone());
            run_bg(window, cx, move || assign_faces_to_person(&shared.lib, &face_ids, pid), move |w, c| on_done(w, c));
        }) as Rc<dyn Fn(i64, &mut Window, &mut App)>
    };
    simple_dialog(
        window,
        cx,
        SimpleCfg {
            title: "Assign to Person",
            width: 360.0,
            new_label,
            existing_label: "Or assign to an existing person:",
            assign_label: "Assign",
            people,
            preselect,
            remove: None,
            on_new,
            on_pick,
        },
    );
}

/// Open a small dialog to assign one face to a person. It lists existing people
/// and offers a New person option. `on_done` runs after a change.
pub fn assign_face_dialog(
    shared: Arc<crate::Shared>,
    face_id: i64,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let people_all = shared.lib.persons().unwrap_or_default();
    let people: Vec<Person> = people_all.iter().map(|(p, _)| p.clone()).collect();
    let on_done: Done = Rc::new(on_done);

    // Removing records a rejection so a re-scan never re-attaches the face.
    let remove = shared.lib.face_by_id(face_id).ok().flatten().filter(|f| f.person_id != 0).map(|face| {
        let pname = people.iter().find(|p| p.id == face.person_id).map(|p| p.name.clone()).unwrap_or_default();
        let person_id = face.person_id;
        let shared = shared.clone();
        let on_done = on_done.clone();
        let action: Done = Rc::new(move |window, cx| {
            let (shared, on_done) = (shared.clone(), on_done.clone());
            run_bg(
                window,
                cx,
                move || shared.lib.reject_face_from_person(face_id, person_id).map_err(|e| e.to_string()),
                move |w, c| on_done(w, c),
            );
        });
        (format!("Not {pname} — remove from this person"), action)
    });

    let on_new = {
        let shared = shared.clone();
        let on_done = on_done.clone();
        Rc::new(move |name: String, window: &mut Window, cx: &mut App| {
            let (shared, on_done) = (shared.clone(), on_done.clone());
            run_bg(
                window,
                cx,
                move || {
                    let pid = shared.lib.create_person(&name).map_err(|e| e.to_string())?;
                    let _ = shared.lib.set_face_person(face_id, pid);
                    let _ = shared.lib.set_person_cover(pid, face_id);
                    Ok(())
                },
                move |w, c| on_done(w, c),
            );
        }) as Rc<dyn Fn(String, &mut Window, &mut App)>
    };
    let on_pick = {
        let shared = shared.clone();
        let on_done = on_done.clone();
        Rc::new(move |pid: i64, window: &mut Window, cx: &mut App| {
            let (shared, on_done) = (shared.clone(), on_done.clone());
            run_bg(
                window,
                cx,
                move || shared.lib.set_face_person(face_id, pid).map_err(|e| e.to_string()),
                move |w, c| on_done(w, c),
            );
        }) as Rc<dyn Fn(i64, &mut Window, &mut App)>
    };
    simple_dialog(
        window,
        cx,
        SimpleCfg {
            title: "Assign Face",
            width: 340.0,
            new_label: "Or name it as a new person:".to_string(),
            existing_label: "Assign to an existing person:",
            assign_label: "Assign",
            people,
            preselect: None,
            remove,
            on_new,
            on_pick,
        },
    );
}

/// A dialog to name one or more unnamed clusters as one new person, or to
/// merge them into an existing person. Runs `on_done` on success.
pub fn name_cluster_dialog(
    shared: Arc<crate::Shared>,
    cluster_ids: Vec<i64>,
    on_done: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if cluster_ids.is_empty() {
        return;
    }
    let people = people_list(&shared.lib);
    let new_label = if cluster_ids.len() > 1 {
        format!("Name these {} groups as one new person:", cluster_ids.len())
    } else {
        "Name this group as a new person:".to_string()
    };
    let on_done: Done = Rc::new(on_done);
    let cluster_ids = Arc::new(cluster_ids);
    let on_new = {
        let shared = shared.clone();
        let cluster_ids = cluster_ids.clone();
        let on_done = on_done.clone();
        Rc::new(move |name: String, window: &mut Window, cx: &mut App| {
            let (shared, cluster_ids, on_done) = (shared.clone(), cluster_ids.clone(), on_done.clone());
            run_bg(window, cx, move || name_clusters(&shared.lib, &cluster_ids, &name), move |w, c| on_done(w, c));
        }) as Rc<dyn Fn(String, &mut Window, &mut App)>
    };
    let on_pick = {
        let shared = shared.clone();
        let on_done = on_done.clone();
        Rc::new(move |pid: i64, window: &mut Window, cx: &mut App| {
            let (shared, cluster_ids, on_done) = (shared.clone(), cluster_ids.clone(), on_done.clone());
            run_bg(
                window,
                cx,
                move || cluster_ids.iter().try_for_each(|&c| assign_cluster_to_person(&shared.lib, c, pid)),
                move |w, c| on_done(w, c),
            );
        }) as Rc<dyn Fn(i64, &mut Window, &mut App)>
    };
    simple_dialog(
        window,
        cx,
        SimpleCfg {
            title: "Name Person",
            width: 360.0,
            new_label,
            existing_label: "Or merge into an existing person:",
            assign_label: "Merge",
            people,
            preselect: None,
            remove: None,
            on_new,
            on_pick,
        },
    );
}

/// The cached or freshly rendered face crop as a GPUI image.
fn load_face_crop(lib: &Library, face_id: i64) -> Option<Arc<RenderImage>> {
    let ft = FaceThumbs::open().ok()?;
    let jpeg = match ft.get(face_id) {
        Ok(Some(j)) => j,
        _ => {
            let face = lib.face_by_id(face_id).ok().flatten()?;
            let photo = lib.photo_by_id(face.photo_id).ok().flatten()?;
            let j = pichouse::thumb::render_face_crop(
                std::path::Path::new(&photo.path),
                photo.orientation,
                (face.bbox_x, face.bbox_y, face.bbox_w, face.bbox_h),
                320,
            )
            .ok()?;
            let _ = ft.put(face_id, &j);
            j
        }
    };
    let rgba = image::load_from_memory(&jpeg).ok()?.into_rgba8();
    Some(crate::thumbs::to_render_image(rgba))
}

enum Status {
    Open,
    Assigned(String),
    Ignored,
}

struct Card {
    face_id: i64,
    picker: Option<Entity<Picker>>,
    input: Entity<InputState>,
    status: Status,
    resolved: Option<i64>,
    image: Option<Arc<RenderImage>>,
}

struct FaceDialog {
    shared: Arc<crate::Shared>,
    people: Vec<Person>,
    cards: Vec<Card>,
    on_assigned: Done,
}

impl FaceDialog {
    fn set_person(&mut self, i: usize, person: i64, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let c = &mut self.cards[i];
        c.status = Status::Assigned(format!("Assigned to {name}"));
        c.resolved = Some(person);
        cx.notify();
        (self.on_assigned.clone())(window, cx);
    }

    fn assign_selected(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.cards[i].picker else { return };
        let Some(p) = picker.read(cx).selected.and_then(|s| self.people.get(s)).cloned() else { return };
        if let Err(e) = self.shared.lib.set_face_person(self.cards[i].face_id, p.id) {
            error(window, cx, e.to_string());
            return;
        }
        self.set_person(i, p.id, p.name, window, cx);
    }

    fn new_person(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.cards[i].input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        let face_id = self.cards[i].face_id;
        let pid = match self.shared.lib.create_person(&name) {
            Ok(p) => p,
            Err(e) => {
                error(window, cx, e.to_string());
                return;
            }
        };
        if let Err(e) = self.shared.lib.set_face_person(face_id, pid) {
            error(window, cx, e.to_string());
            return;
        }
        let _ = self.shared.lib.set_person_cover(pid, face_id);
        self.set_person(i, pid, name, window, cx);
    }

    /// An ignored face has no owner and no group. "Done" does not assign it.
    fn ignore(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(e) = self.shared.lib.set_face_ignored(self.cards[i].face_id) {
            error(window, cx, e.to_string());
            return;
        }
        self.cards[i].status = Status::Ignored;
        cx.notify();
        (self.on_assigned.clone())(window, cx);
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        if let (Some(a), Some(b)) = (self.cards[0].picker.clone(), self.cards[1].picker.clone()) {
            let sa = a.read(cx).selected;
            let sb = b.read(cx).selected;
            a.update(cx, |p, cx| {
                p.selected = sb;
                cx.notify();
            });
            b.update(cx, |p, cx| {
                p.selected = sa;
                cx.notify();
            });
        }
    }

    /// Assign the person still selected in each open card, then report.
    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for i in 0..self.cards.len() {
            if self.cards[i].resolved.is_some() || matches!(self.cards[i].status, Status::Ignored) {
                continue;
            }
            self.assign_selected(i, window, cx);
        }
    }

    fn result(&self) -> Vec<Option<i64>> {
        self.cards.iter().map(|c| c.resolved).collect()
    }
}

impl Render for FaceDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = div().id("face-cards").flex().flex_row().gap_3().overflow_x_scroll();
        for (i, c) in self.cards.iter().enumerate() {
            let mut card = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .w(px(170.0))
                .flex_shrink_0()
                .border_1()
                .border_color(rgb(0x303036))
                .rounded_md()
                .child(
                    div().size(px(110.0)).mx_auto().bg(rgb(0x202024)).when_some(c.image.clone(), |d, im| {
                        d.child(img(im).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Cover))
                    }),
                );
            card = match &c.status {
                Status::Open => {
                    let mut controls = div().flex().flex_col().gap_2();
                    if let Some(p) = &c.picker {
                        controls = controls.child(p.clone()).child(
                            Button::new(("assign", i))
                                .primary()
                                .label("Assign")
                                .on_click(cx.listener(move |this, _, w, cx| this.assign_selected(i, w, cx))),
                        );
                    }
                    controls = controls
                        .child(Input::new(&c.input))
                        .child(
                            Button::new(("new", i))
                                .label("New person")
                                .on_click(cx.listener(move |this, _, w, cx| this.new_person(i, w, cx))),
                        )
                        .child(
                            Button::new(("ignore", i))
                                .label("Ignore")
                                .on_click(cx.listener(move |this, _, w, cx| this.ignore(i, w, cx))),
                        )
                        ;
                    card.child(controls)
                }
                Status::Assigned(t) => card.child(label(t.clone())),
                Status::Ignored => card.child(label("Ignored")),
            };
            row = row.child(card);
        }
        let n = self.cards.len();
        let head = if n > 1 {
            format!("{n} unidentified faces in this photo — assign each:")
        } else {
            "1 unidentified face in this photo:".to_string()
        };
        div().flex().flex_col().gap_2().py_2().child(label(head)).child(row)
    }
}

/// A dialog to resolve every unidentified face in one photo at once: one card
/// per face (its crop, its own assign-to-existing and new-person controls),
/// side by side. Each card resolves on its own. `on_assigned` runs after each
/// per-face assignment or ignore. `on_closed` runs once when the dialog
/// closes ("Done", Escape, or the close button). It receives the person each
/// face ended up assigned to (`None` for a face left open), in the order of
/// `face_ids`, so the caller can use it as the next call's `preselect`.
///
/// `preselect` pre-selects each face's person by position. A position past
/// the end of `face_ids`, or a person no longer in the list, is ignored.
pub fn assign_faces_per_face_dialog(
    shared: Arc<crate::Shared>,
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
    let people = people_list(&shared.lib);
    let n = face_ids.len();
    let on_assigned: Done = Rc::new(on_assigned);
    let on_closed = Rc::new(on_closed);

    let view = cx.new(|cx| {
        let cards: Vec<Card> = face_ids
            .iter()
            .enumerate()
            .map(|(i, &face_id)| {
                let sel = if people.is_empty() {
                    None
                } else {
                    let pos = preselect
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|cid| people.iter().position(|p| p.id == cid));
                    Some(pos.unwrap_or(0))
                };
                let picker = sel.map(|s| cx.new(|_| Picker::new(&people, Some(s), (i + 1) * 100_000, 120.0)));
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Person name"));
                cx.subscribe_in(&input, window, move |this: &mut FaceDialog, _, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.new_person(i, window, cx);
                    }
                })
                .detach();
                Card { face_id, picker, input, status: Status::Open, resolved: None, image: None }
            })
            .collect();
        FaceDialog { shared: shared.clone(), people, cards, on_assigned }
    });

    // Load the crops off the UI thread.
    for (i, &face_id) in face_ids.iter().enumerate() {
        let lib = shared.lib.clone();
        let task = cx.background_executor().spawn(async move { load_face_crop(&lib, face_id) });
        let view = view.clone();
        window
            .spawn(cx, async move |cx| {
                let image = task.await;
                let _ = cx.update(|window, cx| {
                    view.update(cx, |this, cx| {
                        if let Some(old) = std::mem::replace(&mut this.cards[i].image, image) {
                            cx.drop_image(old, Some(window));
                        }
                        cx.notify();
                    });
                });
            })
            .detach();
    }

    let fired = Rc::new(Cell::new(false));
    let fire = {
        let view = view.clone();
        let fired = fired.clone();
        move |window: &mut Window, cx: &mut App| {
            if fired.replace(true) {
                return;
            }
            let result = view.read(cx).result();
            // Free the crop images.
            let images: Vec<_> = view.update(cx, |this, _| this.cards.iter_mut().filter_map(|c| c.image.take()).collect());
            for im in images {
                cx.drop_image(im, Some(window));
            }
            on_closed(result, window, cx);
        }
    };
    let fire = Rc::new(fire);

    window.open_dialog(cx, move |dialog, _, cx| {
        let can_swap = n == 2 && {
            let v = view.read(cx);
            v.cards[0].picker.is_some() && v.cards[1].picker.is_some()
        };
        let mut foot = footer();
        if can_swap {
            let view = view.clone();
            foot = foot.child(Button::new("swap").label("Swap").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.swap(cx));
            }));
        }
        let done = {
            let view = view.clone();
            let fire = fire.clone();
            Button::new("done").primary().label("Done").on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.finish(window, cx));
                fire(window, cx);
                window.close_dialog(cx);
            })
        };
        foot = foot.child(done);
        let fire = fire.clone();
        dialog
            .title("Assign to Person")
            .w(px((n as f32 * 182.0 + 40.0).clamp(420.0, 900.0)))
            .child(view.clone())
            .footer(foot)
            .on_close(move |_, window, cx| fire(window, cx))
    });
}
