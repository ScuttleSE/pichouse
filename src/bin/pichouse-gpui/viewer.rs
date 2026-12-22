//! The photo viewer. It shows one photo at screen size. Left and right keys
//! move through the list. Escape closes the viewer.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::{Photo, PhotoEdit};

use crate::shortcuts::Action;
use crate::thumbs::to_render_image;
use crate::Shared;

const MAX_SIDE: u32 = 3000;
const KEEP: usize = 2;

pub enum ViewerEvent {
    Close,
    Rotate(i64),
}

pub struct Viewer {
    shared: Arc<Shared>,
    photos: Vec<Photo>,
    index: usize,
    images: HashMap<i64, Arc<RenderImage>>,
    loading: HashMap<i64, ()>,
    failed: HashMap<i64, ()>,
    pub focus: FocusHandle,
    wheel: f32,
    show: Option<Slideshow>,
}

/// A running slideshow. The timer task stops when `gen` changes.
struct Slideshow {
    order: Vec<usize>,
    pos: usize,
    secs: u64,
    looped: bool,
    paused: bool,
    gen: u64,
    was_fullscreen: bool,
}

impl EventEmitter<ViewerEvent> for Viewer {}

impl Viewer {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        Viewer {
            shared,
            photos: Vec::new(),
            index: 0,
            images: HashMap::new(),
            loading: HashMap::new(),
            failed: HashMap::new(),
            focus: cx.focus_handle(),
            wheel: 0.0,
            show: None,
        }
    }

    pub fn open(&mut self, photos: Vec<Photo>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.photos = photos;
        self.index = index;
        self.failed.clear();
        self.prune(window, cx);
        self.ensure(cx);
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_slideshow(window, cx);
        for (_, img) in self.images.drain() {
            cx.drop_image(img, Some(window));
        }
        self.photos.clear();
    }

    fn wanted_ids(&self) -> Vec<i64> {
        let lo = self.index.saturating_sub(1);
        let hi = (self.index + 1).min(self.photos.len().saturating_sub(1));
        let mut ids = vec![];
        if let Some(p) = self.photos.get(self.index) {
            ids.push(p.id);
        }
        for i in [hi, lo] {
            if let Some(p) = self.photos.get(i) {
                if !ids.contains(&p.id) {
                    ids.push(p.id);
                }
            }
        }
        ids
    }

    fn prune(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keep = self.wanted_ids();
        let drop: Vec<i64> = self
            .images
            .keys()
            .filter(|id| !keep.contains(id))
            .copied()
            .collect();
        if self.images.len() > KEEP + 1 {
            for id in drop {
                if let Some(img) = self.images.remove(&id) {
                    cx.drop_image(img, Some(window));
                }
            }
        }
    }

    fn ensure(&mut self, cx: &mut Context<Self>) {
        for id in self.wanted_ids() {
            if self.images.contains_key(&id) || self.loading.contains_key(&id) || self.failed.contains_key(&id) {
                continue;
            }
            let Some(p) = self.photos.iter().find(|p| p.id == id).cloned() else { continue };
            self.loading.insert(id, ());
            let lib = self.shared.lib.clone();
            let work = cx.background_executor().spawn(async move {
                let edit: PhotoEdit = lib
                    .photo_edits_for_photos(&[p.id])
                    .ok()
                    .and_then(|mut m| m.remove(&p.id))
                    .unwrap_or_default();
                pichouse::thumb::decode_for_view(std::path::Path::new(&p.path), p.orientation, &edit, MAX_SIDE)
                    .ok()
                    .map(to_render_image)
            });
            cx.spawn(async move |this, cx| {
                let img = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.loading.remove(&id);
                    match img {
                        Some(img) => {
                            this.images.insert(id, img);
                        }
                        None => {
                            this.failed.insert(id, ());
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.photos.len() as isize;
        if n == 0 {
            return;
        }
        let next = (self.index as isize + delta).clamp(0, n - 1) as usize;
        if next != self.index {
            self.index = next;
            self.prune(window, cx);
            self.ensure(cx);
            cx.notify();
        }
    }

    fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.photos.get_mut(self.index) else { return };
        p.orientation = (p.orientation + 90) % 360;
        let id = p.id;
        if let Some(img) = self.images.remove(&id) {
            cx.drop_image(img, Some(window));
        }
        cx.emit(ViewerEvent::Rotate(id));
        self.ensure(cx);
        cx.notify();
    }

    /// Start a slideshow from the current photo. The options come from the
    /// Slideshow settings.
    pub fn start_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use pichouse::prefs;
        let len = self.photos.len();
        if len == 0 {
            return;
        }
        let lib = &self.shared.lib;
        let get = |k: &str, d: &str| lib.get_setting(k, d).unwrap_or_else(|_| d.to_string());
        let secs = get(prefs::KEY_SLIDESHOW_SECS, &prefs::DEFAULT_SLIDESHOW_SECS.to_string())
            .parse::<u64>()
            .unwrap_or(prefs::DEFAULT_SLIDESHOW_SECS as u64)
            .clamp(1, 120);
        let shuffle = get(prefs::KEY_SLIDESHOW_SHUFFLE, "0") == "1";
        let looped = get(prefs::KEY_SLIDESHOW_LOOP, "1") == "1";
        let mut order: Vec<usize> = (0..len).collect();
        if shuffle {
            shuffle_indices(&mut order);
        }
        if let Some(p) = order.iter().position(|&i| i == self.index) {
            order.swap(0, p);
        }
        let gen = self.show.as_ref().map_or(0, |s| s.gen) + 1;
        let was_fullscreen = window.is_fullscreen();
        if !was_fullscreen {
            window.toggle_fullscreen();
        }
        self.show = Some(Slideshow { order, pos: 0, secs, looped, paused: false, gen, was_fullscreen });
        self.arm_timer(gen, secs, window, cx);
        cx.notify();
    }

    fn arm_timer(&mut self, gen: u64, secs: u64, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(std::time::Duration::from_secs(secs)).await;
            let go = this.update_in(cx, |v, window, cx| {
                if v.show.as_ref().map(|s| s.gen) != Some(gen) {
                    return false;
                }
                if v.advance(window, cx) {
                    return true;
                }
                v.stop_slideshow(window, cx);
                false
            });
            if !matches!(go, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    pub fn stop_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.show.take() else { return };
        if !s.was_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        cx.notify();
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(s) = self.show.as_mut() else { return false };
        if s.paused {
            return true;
        }
        let mut pos = s.pos + 1;
        if pos >= s.order.len() {
            if !s.looped {
                return false;
            }
            pos = 0;
        }
        s.pos = pos;
        self.index = s.order[pos];
        self.prune(window, cx);
        self.ensure(cx);
        cx.notify();
        true
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if let Some(s) = self.show.as_mut() {
            match key {
                "space" => {
                    s.paused = !s.paused;
                    cx.notify();
                    return;
                }
                "escape" => return self.stop_slideshow(window, cx),
                _ => {}
            }
        }
        let sc = crate::shortcuts::Shortcuts::load(&self.shared.lib);
        match sc.action(key) {
            Some(Action::Prev) => return self.step(-1, window, cx),
            Some(Action::Next) => return self.step(1, window, cx),
            Some(Action::Rotate) => return self.rotate(window, cx),
            Some(Action::Close) => {
                self.stop_slideshow(window, cx);
                return cx.emit(ViewerEvent::Close);
            }
            None => {}
        }
        match key {
            "pageup" | "backspace" => self.step(-1, window, cx),
            "pagedown" | "space" => self.step(1, window, cx),
            "home" => self.step(-(self.photos.len() as isize), window, cx),
            "end" => self.step(self.photos.len() as isize, window, cx),
            "escape" => cx.emit(ViewerEvent::Close),
            _ => {}
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let photo = self.photos.get(self.index);
        let title = photo
            .map(|p| format!("{}   ({} / {})", p.filename, self.index + 1, self.photos.len()))
            .unwrap_or_default();
        let body = match photo {
            Some(p) => match self.images.get(&p.id) {
                Some(image) => img(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
                None if self.failed.contains_key(&p.id) => div().child("Cannot open this file").into_any_element(),
                None => div().child("Loading…").into_any_element(),
            },
            None => div().into_any_element(),
        };
        div()
            .id("viewer")
            .key_context("Viewer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, window, cx| {
                this.wheel += f32::from(ev.delta.pixel_delta(px(20.0)).y);
                if this.wheel >= 60.0 {
                    this.wheel = 0.0;
                    this.step(-1, window, cx);
                } else if this.wheel <= -60.0 {
                    this.wheel = 0.0;
                    this.step(1, window, cx);
                }
            }))
            .absolute()
            .inset_0()
            .bg(rgb(0x0e0e10))
            .flex()
            .flex_col()
            .when(self.show.is_none(), |d| d.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .child(
                        div()
                            .id("viewer-back")
                            .px_2()
                            .rounded_sm()
                            .bg(rgb(0x333338))
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ViewerEvent::Close)))
                            .child("← Back"),
                    )
                    .child(title)
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("viewer-slideshow")
                            .px_2()
                            .rounded_sm()
                            .bg(rgb(0x333338))
                            .hover(|d| d.bg(rgb(0x3a3a44)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| this.start_slideshow(window, cx)))
                            .child("Slideshow"),
                    ),
            ))
            .when(self.show.as_ref().is_some_and(|s| s.paused), |d| {
                d.child(
                    div()
                        .absolute()
                        .top_4()
                        .right_4()
                        .px_3()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(0x202024))
                        .text_color(rgb(0xdddddd))
                        .child("Paused"),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(0x888888))
                    .child(body),
            )
    }
}

fn shuffle_indices(v: &mut [usize]) {
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15)
        | 1;
    for i in (1..v.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        v.swap(i, (seed % (i as u64 + 1)) as usize);
    }
}
