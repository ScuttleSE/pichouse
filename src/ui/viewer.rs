//! The viewer shows one photo or video. Left and right keys
//! move through the list. Escape closes the viewer.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::{Photo, PhotoEdit};

use crate::shortcuts::Action;
use crate::thumbs::to_render_image;
use crate::viewer_video::{VideoEvent, Sound, Video, Worker};
use crate::Shared;

const MAX_SIDE: u32 = 3000;
const KEEP: usize = 2;

fn destination(files: &[Photo], index: usize, delta: isize, slideshow: bool) -> usize {
    let last = files.len().saturating_sub(1);
    let next = index.saturating_add_signed(delta).min(last);
    if !slideshow { return next; }
    // Home and End start at the boundary and search toward the current photo.
    match delta {
        -1 => (0..index).rev().find(|&i| !files[i].is_video),
        1 => (index + 1..files.len()).find(|&i| !files[i].is_video),
        d if d < 0 => files.iter().position(|p| !p.is_video),
        _ => files.iter().rposition(|p| !p.is_video),
    }.unwrap_or(index)
}

#[cfg(test)]
mod tests {
    use super::{destination, Photo};

    #[test]
    fn mixed_navigation_and_photo_slideshow() {
        let files = [true, false, true, true, false, true].map(|is_video| Photo {
            is_video, ..Default::default()
        });
        for i in 0..files.len() {
            assert_eq!(destination(&files, i, 1, false), (i + 1).min(5));
            assert_eq!(destination(&files, i, -1, false), i.saturating_sub(1));
        }
        for (index, delta, expected) in [(1, 1, 4), (4, -1, 1), (4, 1, 4), (1, -1, 1), (4, -6, 1), (1, 6, 4)] {
            assert_eq!(destination(&files, index, delta, true), expected);
        }
    }
}

pub enum ViewerEvent {
    SavedFrame(i64),
    Layout,
    Close,
    Rotate(i64),
    /// The viewer shows this photo now.
    Current(Photo),
    /// The user finished a crop drag.
    CropDone(CropPermille),
    /// A face got a new owner. The root reloads the sidebar and the grid.
    FacesChanged,
}

pub type CropPermille = crate::editor::CropPermille;

pub struct Viewer {
    shared: Arc<Shared>,
    photos: Vec<Photo>,
    index: usize,
    worker: Option<Worker>,
    video: Option<Entity<Video>>,
    video_events: Option<Subscription>,
    video_fullscreen: Option<bool>,
    sound: Sound,
    images: HashMap<i64, Arc<RenderImage>>,
    loading: HashMap<i64, ()>,
    failed: HashMap<i64, ()>,
    pub focus: FocusHandle,
    wheel: f32,
    show: Option<Slideshow>,
    /// Show the untouched original.
    original: bool,
    /// The crop rectangle while the crop overlay is on.
    crop: Option<CropPermille>,
    drag_start: Option<Point<Pixels>>,
    /// The bounds of the image area, from the last paint.
    area: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Bumped when the decode options change. A late decode is dropped.
    img_gen: u64,
    /// True while the face boxes show.
    show_faces: bool,
    /// The face boxes of one photo: (photo id, boxes).
    faces: (i64, Vec<crate::faceboxes::FaceBox>),
}

/// A running slideshow. The timer task stops when `gen` changes.
struct Slideshow {
    order: Vec<usize>,
    pos: usize,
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
            worker: None,
            video: None,
            video_events: None,
            video_fullscreen: None,
            sound: Sound::default(),
            images: HashMap::new(),
            loading: HashMap::new(),
            failed: HashMap::new(),
            focus: cx.focus_handle(),
            wheel: 0.0,
            show: None,
            original: false,
            crop: None,
            drag_start: None,
            area: Default::default(),
            img_gen: 0,
            show_faces: false,
            faces: (0, Vec::new()),
        }
    }

    pub fn open(&mut self, photos: Vec<Photo>, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.photos = photos;
        self.index = index;
        self.failed.clear();
        self.select_media(window, cx);
    }

    fn stop_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.video_events = None;
        if let Some(video) = self.video.take() {
            self.sound = video.update(cx, |v, cx| v.stop(window, cx));
        }
    }

    pub fn video_fullscreen(&self) -> bool { self.video_fullscreen.is_some() }

    fn set_video_fullscreen(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.video_fullscreen() == on { return; }
        if on {
            let already_full = window.is_fullscreen();
            self.video_fullscreen = Some(already_full);
            if !already_full { window.toggle_fullscreen(); }
        } else if self.video_fullscreen.take() == Some(false) && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
        if let Some(v) = &self.video {
            v.update(cx, |v, cx| { v.fullscreen = on; cx.notify(); });
        }
        self.focus.focus(window, cx);
        cx.emit(ViewerEvent::Layout);
        cx.notify();
    }

    fn select_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_video(window, cx);
        if let Some(p) = self.photos.get(self.index).filter(|p| p.is_video) {
            let full = self.video_fullscreen();
            let worker = self.worker.get_or_insert_with(|| Worker::new(self.shared.lib.clone()));
            let video = cx.new(|cx| Video::new(worker, self.shared.clone(), p, self.sound, self.focus.clone(), full, window, cx));
            self.video_events = Some(cx.subscribe_in(&video, window, |v, _, event: &VideoEvent, window, cx| {
                match event {
                    VideoEvent::Fullscreen => v.set_video_fullscreen(!v.video_fullscreen(), window, cx),
                    VideoEvent::SavedFrame(id) => cx.emit(ViewerEvent::SavedFrame(*id)),
                }
            }));
            self.video = Some(video);
        } else {
            self.set_video_fullscreen(false, window, cx);
        }
        self.prune(window, cx);
        self.ensure(cx);
        self.emit_current(cx);
        cx.notify();
    }

    fn emit_current(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.photos.get(self.index) {
            cx.emit(ViewerEvent::Current(p.clone()));
        }
        self.load_faces(cx);
    }

    fn toggle_faces(&mut self, cx: &mut Context<Self>) {
        self.show_faces = !self.show_faces;
        self.load_faces(cx);
        cx.notify();
    }

    /// Load the face boxes of the current photo when the boxes show.
    fn load_faces(&mut self, cx: &mut Context<Self>) {
        let Some(pid) = self.photos.get(self.index).map(|p| p.id) else { return };
        if !self.show_faces || self.video.is_some() {
            return;
        }
        let lib = self.shared.lib.clone();
        let work = cx
            .background_executor()
            .spawn(async move { crate::faceboxes::load(&lib, &[pid], crate::faceboxes::Kind::Both) });
        cx.spawn(async move |this, cx| {
            let mut map = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.photos.get(this.index).map(|p| p.id) == Some(pid) {
                    this.faces = (pid, map.remove(&pid).unwrap_or_default());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Open the assign dialog for a face. After a change, load the boxes
    /// again and tell the root.
    fn assign_face(&mut self, b: &crate::faceboxes::FaceBox, window: &mut Window, cx: &mut Context<Self>) {
        log::debug!("viewer: assign face {} style = {}", b.id, b.style);
        let me = cx.entity().downgrade();
        let done = move |_: &mut Window, cx: &mut App| {
            let _ = me.update(cx, |v, cx| {
                v.load_faces(cx);
                cx.emit(ViewerEvent::FacesChanged);
            });
        };
        if b.style {
            crate::characters::assign_style_face_dialog(self.shared.clone(), b.id, done, window, cx);
        } else {
            crate::people::assign_face_dialog(self.shared.clone(), b.id, done, window, cx);
        }
    }

    /// The face boxes of the current photo, placed on the displayed image.
    fn face_overlay(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.photos.get(self.index)?;
        if !self.show_faces || self.crop.is_some() || self.faces.0 != p.id {
            return None;
        }
        let r = self.image_rect()?;
        let a = self.area.get();
        let rect = (
            f32::from(r.origin.x - a.origin.x),
            f32::from(r.origin.y - a.origin.y),
            f32::from(r.size.width),
            f32::from(r.size.height),
        );
        let mut d = div().absolute().inset_0();
        for (i, b) in self.faces.1.iter().enumerate() {
            let el = crate::faceboxes::element(b, rect, false).id(("vface", i));
            if b.id == 0 {
                d = d.child(el);
                continue;
            }
            let b = b.clone();
            d = d.child(
                el.cursor_pointer()
                    .hover(|s| s.bg(rgba(0xffffff22)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.assign_face(&b, window, cx);
                    })),
            );
        }
        Some(d)
    }

    pub fn is_slideshow(&self) -> bool {
        self.show.is_some()
    }

    /// Drop all decoded images and decode again.
    fn redecode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.img_gen += 1;
        for (_, img) in self.images.drain() {
            cx.drop_image(img, Some(window));
        }
        self.loading.clear();
        self.failed.clear();
        self.ensure(cx);
        cx.notify();
    }

    /// The edit of a photo changed. Decode it again.
    pub fn reload(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.photos.iter().any(|p| p.id == id) {
            self.redecode(window, cx);
        }
    }

    pub fn set_original(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.original != on {
            self.original = on;
            self.redecode(window, cx);
        }
    }

    /// Turn the crop overlay on or off. The image shows without its crop
    /// while the overlay is on.
    pub fn set_crop_mode(&mut self, on: bool, rect: CropPermille, window: &mut Window, cx: &mut Context<Self>) {
        let rect = if rect.2 > 0 && rect.3 > 0 { rect } else { (0, 0, 1000, 1000) };
        let was = self.crop.is_some();
        self.crop = on.then_some(rect);
        self.drag_start = None;
        if was != on {
            self.redecode(window, cx);
        }
        cx.notify();
    }

    /// The displayed image rectangle inside the area, in window pixels.
    fn image_rect(&self) -> Option<Bounds<Pixels>> {
        let p = self.photos.get(self.index)?;
        let img = self.images.get(&p.id)?;
        let sz = img.size(0);
        let (iw, ih) = (sz.width.0 as f32, sz.height.0 as f32);
        let a = self.area.get();
        let (aw, ah) = (f32::from(a.size.width), f32::from(a.size.height));
        if iw <= 0.0 || ih <= 0.0 || aw <= 0.0 || ah <= 0.0 {
            return None;
        }
        let k = (aw / iw).min(ah / ih);
        let (dw, dh) = (iw * k, ih * k);
        Some(Bounds {
            origin: point(a.origin.x + px((aw - dw) / 2.0), a.origin.y + px((ah - dh) / 2.0)),
            size: size(px(dw), px(dh)),
        })
    }

    /// Dim the image outside the crop rectangle and outline the rectangle.
    fn crop_overlay(&self) -> Option<Div> {
        let (cx0, cy0, cw, ch) = self.crop?;
        let r = self.image_rect()?;
        let a = self.area.get();
        let (ox, oy) = (f32::from(r.origin.x - a.origin.x), f32::from(r.origin.y - a.origin.y));
        let (iw, ih) = (f32::from(r.size.width), f32::from(r.size.height));
        let x = ox + iw * cx0 as f32 / 1000.0;
        let y = oy + ih * cy0 as f32 / 1000.0;
        let w = iw * cw as f32 / 1000.0;
        let h = ih * ch as f32 / 1000.0;
        let shade = |l: f32, t: f32, w: f32, h: f32| {
            div().absolute().left(px(l)).top(px(t)).w(px(w.max(0.0))).h(px(h.max(0.0))).bg(rgba(0x0000_0080))
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .child(shade(ox, oy, iw, y - oy))
                .child(shade(ox, y + h, iw, oy + ih - y - h))
                .child(shade(ox, y, x - ox, h))
                .child(shade(x + w, y, ox + iw - x - w, h))
                .child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(w))
                        .h(px(h))
                        .border_1()
                        .border_color(rgba(0xffff_ffe6)),
                ),
        )
    }

    fn drag_to(&mut self, end: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(start), Some(r)) = (self.drag_start, self.image_rect()) else { return };
        let to = |v: Pixels, o: Pixels, span: Pixels| {
            ((f32::from(v - o) / f32::from(span)) * 1000.0).round().clamp(0.0, 1000.0) as i32
        };
        let x0 = to(start.x.min(end.x), r.origin.x, r.size.width);
        let y0 = to(start.y.min(end.y), r.origin.y, r.size.height);
        let x1 = to(start.x.max(end.x), r.origin.x, r.size.width);
        let y1 = to(start.y.max(end.y), r.origin.y, r.size.height);
        if x1 - x0 >= 10 && y1 - y0 >= 10 {
            self.crop = Some((x0, y0, x1 - x0, y1 - y0));
            cx.notify();
        }
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_video(window, cx);
        self.set_video_fullscreen(false, window, cx);
        self.img_gen += 1;
        self.loading.clear();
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
        if let Some(p) = self.photos.get(self.index).filter(|p| !p.is_video) {
            ids.push(p.id);
        }
        for i in [hi, lo] {
            if let Some(p) = self.photos.get(i) {
                if !p.is_video && !ids.contains(&p.id) {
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
            let (original, no_crop, gen) = (self.original, self.crop.is_some(), self.img_gen);
            let work = cx.background_executor().spawn(async move {
                let edit: PhotoEdit = lib
                    .photo_edits_for_photos(&[p.id])
                    .ok()
                    .and_then(|mut m| m.remove(&p.id))
                    .unwrap_or_default();
                let mut edit = if original { PhotoEdit::default() } else { edit };
                if no_crop {
                    (edit.crop_x, edit.crop_y, edit.crop_w, edit.crop_h) = (0, 0, 0, 0);
                }
                if p.path.starts_with("immich://") {
                    let bytes = crate::immich_media::preview(&lib, &p.path)?;
                    return Some(to_render_image(image::load_from_memory(&bytes).ok()?.into_rgba8()));
                }
                use pichouse::db::problems::Problem;
                let result = pichouse::thumb::decode_for_view(std::path::Path::new(&p.path), p.orientation, &edit, MAX_SIDE);
                match &result {
                    Ok(_) => {
                        lib.record_problem((&p).into(), Problem::Read, None);
                        lib.record_problem((&p).into(), Problem::Image, None);
                    }
                    Err(e) => lib.record_problem((&p).into(), pichouse::media_check::image_error(e), Some(&e.to_string())),
                }
                result.ok().map(to_render_image)
            });
            cx.spawn(async move |this, cx| {
                let img = work.await;
                let _ = this.update(cx, |this, cx| {
                    if this.img_gen != gen {
                        return;
                    }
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
        let next = destination(&self.photos, self.index, delta, self.show.is_some());
        if next != self.index {
            self.index = next;
            self.select_media(window, cx);
        }
    }

    fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.photos.get_mut(self.index) else { return };
        if p.is_video { return; }
        p.orientation = (p.orientation + 90) % 360;
        let id = p.id;
        if let Some(img) = self.images.remove(&id) {
            cx.drop_image(img, Some(window));
        }
        cx.emit(ViewerEvent::Rotate(id));
        self.ensure(cx);
        self.emit_current(cx);
        cx.notify();
    }

    /// Start a slideshow from the current photo. The options come from the
    /// Slideshow settings.
    pub fn start_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use pichouse::prefs;
        let len = self.photos.len();
        if len == 0 || self.video.is_some() {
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
        let mut order: Vec<usize> = (0..len).filter(|&i| !self.photos[i].is_video).collect();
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
        self.show = Some(Slideshow { order, pos: 0, looped, paused: false, gen, was_fullscreen });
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
        self.emit_current(cx);
        cx.notify();
        true
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if self.video_fullscreen() && key == "escape" {
            return self.set_video_fullscreen(false, window, cx);
        }
        if let Some(video) = &self.video {
            let mods = &ev.keystroke.modifiers;
            if !mods.control && !mods.alt && !mods.platform && video.update(cx, |v, cx| v.key(key, window, cx)) {
                cx.stop_propagation();
                return;
            }
        }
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
            Some(p) if p.is_video => div().size_full().children(self.video.clone()).into_any_element(),
            Some(p) => match self.images.get(&p.id) {
                Some(image) => {
                    let area = self.area.clone();
                    div()
                        .id("viewer-area")
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .child(img(image.clone()).absolute().inset_0().size_full().object_fit(ObjectFit::Contain))
                        .child(
                            canvas(move |b, _, _| area.set(b), |_, _, _, _| {})
                                .absolute()
                                .inset_0(),
                        )
                        .when_some(self.crop_overlay(), |d, o| d.child(o))
                        .when_some(self.face_overlay(cx), |d, o| d.child(o))
                        .when(self.crop.is_some(), |d| {
                            d.cursor_crosshair()
                                .on_mouse_down(MouseButton::Left, cx.listener(|this, e: &MouseDownEvent, _, cx| {
                                    this.drag_start = Some(e.position);
                                    cx.stop_propagation();
                                }))
                                .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                                    if e.dragging() {
                                        this.drag_to(e.position, cx);
                                    }
                                }))
                                .on_mouse_up(MouseButton::Left, cx.listener(|this, e: &MouseUpEvent, _, cx| {
                                    if this.drag_start.is_some() {
                                        this.drag_to(e.position, cx);
                                        this.drag_start = None;
                                        if let Some(c) = this.crop {
                                            cx.emit(ViewerEvent::CropDone(c));
                                        }
                                    }
                                }))
                        })
                        .into_any_element()
                }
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
            .when(self.show.is_none() && !self.video_fullscreen(), |d| d.child(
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
                    .when(self.video.is_none(), |d| d.child(
                        div()
                            .id("viewer-faces")
                            .px_2()
                            .rounded_sm()
                            .bg(if self.show_faces { rgb(0x2f4f7f) } else { rgb(0x333338) })
                            .hover(|d| d.bg(rgb(0x3a3a44)))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_faces(cx)))
                            .child("Faces"),
                    )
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
                    )),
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
