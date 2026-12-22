//! The non-destructive edit panel, hosted as the "Edit" tab of the properties
//! panel. Every change writes the `photo_edits` row and sends
//! `EditEvent::Changed`. The original file never changes.

use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::{LevelPreset, Levels, Photo, PhotoEdit};

use crate::settings as s;
use crate::Shared;

/// Crop rectangle in per-mille: x, y, width, height. Width or height 0 means no crop.
pub type CropPermille = (i32, i32, i32, i32);

pub enum EditEvent {
    /// The stored edit of this photo changed. The lead reloads the viewer image and the grid thumbnail.
    Changed(i64),
    /// Turn the viewer crop overlay on or off, with the start rectangle.
    CropMode(bool, CropPermille),
    /// Show the untouched original (true) or the edited image (false).
    ShowOriginal(bool),
    /// Export this photo.
    Export(Photo),
}

const HIST_W: f32 = 256.0;
const HIST_H: f32 = 60.0;
const BARS: usize = 128;
const CH_COLORS: [u32; 3] = [0xd94d4d, 0x4dcc4d, 0x6680e6];
const CH_NAMES: [&str; 3] = ["Red", "Green", "Blue"];

/// A level marker being dragged.
#[derive(Clone, Copy)]
struct Drag {
    ch: usize,
    marker: u8,
    start_x: f32,
    start_val: f32,
}

type Hist = [Vec<u32>; 3];

pub struct EditPanel {
    shared: Arc<Shared>,
    photo: Option<Photo>,
    edit: PhotoEdit,
    presets: Vec<LevelPreset>,
    selected_preset: Option<i64>,
    hist: Option<Arc<Hist>>,
    small: Option<Arc<image::RgbaImage>>,
    hist_gen: u64,
    debounce: u64,
    committing: bool,
    dirty: bool,
    resync: bool,
    crop_on: bool,
    show_orig: bool,
    drag: Option<Drag>,
    sliders: Vec<Entity<SliderState>>,
    crop_in: Vec<Entity<InputState>>,
    lv_in: Vec<Entity<InputState>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<EditEvent> for EditPanel {}

enum Source {
    Local(String),
    Immich(String, String, String),
}

fn parse_immich(path: &str) -> Option<(i64, String)> {
    let rest = path.strip_prefix("immich://")?;
    let (sid, asset) = rest.split_once('/')?;
    let sid: i64 = sid.parse().ok()?;
    if asset.is_empty() {
        return None;
    }
    Some((sid, asset.to_string()))
}

/// Load the full image and shrink it to at most 1024 px.
fn load_small(source: &Source) -> Option<image::RgbaImage> {
    let img = match source {
        Source::Local(path) => image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?
            .to_rgba8(),
        Source::Immich(base, key, asset) => {
            let client = pichouse::immich::Client::new(base, key);
            let bytes = client.asset_original(asset).ok()?;
            image::load_from_memory(&bytes).ok()?.to_rgba8()
        }
    };
    Some(if img.width().max(img.height()) > 1024 {
        image::imageops::thumbnail(&img, 1024, 1024)
    } else {
        img
    })
}

fn histogram(img: &image::RgbaImage) -> Hist {
    let mut h = [vec![0u32; 256], vec![0u32; 256], vec![0u32; 256]];
    for px in img.pixels() {
        h[0][px.0[0] as usize] += 1;
        h[1][px.0[1] as usize] += 1;
        h[2][px.0[2] as usize] += 1;
    }
    h
}

fn channel_vals(l: &Levels, ch: usize) -> (i32, i32, i32) {
    match ch {
        0 => (l.r_black, l.r_white, l.r_gamma_mille),
        1 => (l.g_black, l.g_white, l.g_gamma_mille),
        _ => (l.b_black, l.b_white, l.b_gamma_mille),
    }
}

fn set_channel_val(l: &mut Levels, ch: usize, kind: usize, v: i32) {
    match (ch, kind) {
        (0, 0) => l.r_black = v,
        (0, 1) => l.r_white = v,
        (0, 2) => l.r_gamma_mille = v,
        (1, 0) => l.g_black = v,
        (1, 1) => l.g_white = v,
        (1, 2) => l.g_gamma_mille = v,
        (2, 0) => l.b_black = v,
        (2, 1) => l.b_white = v,
        (2, 2) => l.b_gamma_mille = v,
        _ => {}
    }
}

/// The 0..255 position of the gamma marker.
fn gamma_pos(black: i32, white: i32, gamma_m: i32) -> f32 {
    let gamma = gamma_m.max(1) as f32 / 1000.0;
    black as f32 + (white - black) as f32 * 0.5f32.powf(gamma)
}

impl EditPanel {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        let ranges = [(-15.0, 15.0, 0.1), (-100.0, 100.0, 1.0), (-100.0, 100.0, 1.0)];
        let mut sliders = Vec::new();
        for (kind, (lo, hi, step)) in ranges.into_iter().enumerate() {
            let st = cx.new(|_| SliderState::new().min(lo).max(hi).step(step).default_value(0.0));
            subs.push(cx.subscribe_in(&st, window, move |this, _, e: &SliderEvent, _w, cx| match e {
                SliderEvent::Change(v) => this.slider_changed(kind, v.start(), false, cx),
                SliderEvent::Release(v) => this.slider_changed(kind, v.start(), true, cx),
            }));
            sliders.push(st);
        }
        let mut crop_in = Vec::new();
        let mut lv_in = Vec::new();
        for i in 0..13usize {
            let inp = cx.new(|cx| InputState::new(window, cx).default_value("0"));
            subs.push(cx.subscribe_in(&inp, window, move |this, _, e: &InputEvent, _w, cx| {
                if matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.input_changed(i, cx);
                }
            }));
            if i < 4 {
                crop_in.push(inp);
            } else {
                lv_in.push(inp);
            }
        }
        EditPanel {
            shared,
            photo: None,
            edit: PhotoEdit::default(),
            presets: Vec::new(),
            selected_preset: None,
            hist: None,
            small: None,
            hist_gen: 0,
            debounce: 0,
            committing: false,
            dirty: false,
            resync: false,
            crop_on: false,
            show_orig: false,
            drag: None,
            sliders,
            crop_in,
            lv_in,
            _subs: subs,
        }
    }

    /// Bind the panel to a photo. The same photo again does nothing.
    pub fn set_photo(&mut self, photo: Option<Photo>, _window: &mut Window, cx: &mut Context<Self>) {
        let photo = photo.filter(|p| !p.is_video);
        match (&self.photo, &photo) {
            (Some(a), Some(b)) if a.id == b.id && a.path == b.path => return,
            (None, None) => return,
            _ => {}
        }
        if self.crop_on {
            self.crop_on = false;
            cx.emit(EditEvent::CropMode(false, (0, 0, 0, 0)));
        }
        if self.show_orig {
            self.show_orig = false;
            cx.emit(EditEvent::ShowOriginal(false));
        }
        self.debounce += 1;
        self.hist = None;
        self.small = None;
        self.drag = None;
        self.selected_preset = None;
        self.hist_gen += 1;
        if let Some(p) = &photo {
            self.edit = self.shared.lib.photo_edit(p.id).unwrap_or(PhotoEdit {
                photo_id: p.id,
                ..Default::default()
            });
            self.presets = self.shared.lib.level_presets().unwrap_or_default();
        }
        self.photo = photo;
        self.resync = true;
        self.start_load(cx);
        cx.notify();
    }

    /// The viewer overlay calls this after a crop drag.
    pub fn set_crop(&mut self, crop: CropPermille, cx: &mut Context<Self>) {
        self.edit.crop_x = crop.0;
        self.edit.crop_y = crop.1;
        self.edit.crop_w = crop.2;
        self.edit.crop_h = crop.3;
        self.resync = true;
        self.commit(cx);
        cx.notify();
    }

    fn source(&self) -> Option<Source> {
        let photo = self.photo.as_ref()?;
        if let Some((sid, asset)) = parse_immich(&photo.path) {
            let srv = self.shared.lib.immich_server(sid).ok()??;
            Some(Source::Immich(srv.base_url, srv.api_key, asset))
        } else {
            Some(Source::Local(photo.path.clone()))
        }
    }

    fn start_load(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source() else { return };
        let generation = self.hist_gen;
        let work = cx.background_executor().spawn(async move {
            let small = load_small(&source)?;
            let h = histogram(&small);
            Some((Arc::new(small), Arc::new(h)))
        });
        cx.spawn(async move |this, cx| {
            let res = work.await;
            let _ = this.update(cx, |t, cx| {
                if t.hist_gen != generation {
                    return;
                }
                if let Some((small, h)) = res {
                    t.small = Some(small);
                    t.hist = Some(h);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Write the edit in the background, then tell the lead.
    fn commit(&mut self, cx: &mut Context<Self>) {
        let Some(photo) = self.photo.clone() else { return };
        if photo.id == 0 {
            return;
        }
        if self.committing {
            self.dirty = true;
            return;
        }
        self.committing = true;
        let edit = self.edit.clone();
        let shared = self.shared.clone();
        let work = cx.background_executor().spawn(async move {
            let rev = shared.lib.set_photo_edit(&edit);
            if rev.is_ok() {
                let _ = shared.gen.invalidate(&photo.hash);
            }
            (photo.id, rev)
        });
        cx.spawn(async move |this, cx| {
            let (id, rev) = work.await;
            let _ = this.update(cx, |t, cx| {
                t.committing = false;
                match rev {
                    Ok(rev) => {
                        if t.photo.as_ref().map(|p| p.id) == Some(id) {
                            t.edit.edit_rev = rev;
                        }
                        cx.emit(EditEvent::Changed(id));
                    }
                    Err(e) => log::warn!("edit: save failed: {e}"),
                }
                if std::mem::take(&mut t.dirty) {
                    t.commit(cx);
                }
            });
        })
        .detach();
    }

    fn commit_soon(&mut self, cx: &mut Context<Self>) {
        self.debounce += 1;
        let g = self.debounce;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let _ = this.update(cx, |t, cx| {
                if t.debounce == g {
                    t.commit(cx);
                }
            });
        })
        .detach();
    }

    fn slider_changed(&mut self, kind: usize, v: f32, release: bool, cx: &mut Context<Self>) {
        if self.photo.is_none() {
            return;
        }
        match kind {
            0 => self.edit.straighten_mdeg = (v * 1000.0).round() as i32,
            1 => self.edit.brightness = v.round() as i32,
            _ => self.edit.contrast = v.round() as i32,
        }
        if release {
            self.debounce += 1;
            self.commit(cx);
        } else {
            self.commit_soon(cx);
        }
        cx.notify();
    }

    fn input_changed(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.photo.is_none() {
            return;
        }
        let text = if i < 4 {
            self.crop_in[i].read(cx).value().to_string()
        } else {
            self.lv_in[i - 4].read(cx).value().to_string()
        };
        let before = self.edit.clone();
        if let Ok(v) = text.trim().parse::<i32>() {
            if i < 4 {
                let v = v.clamp(0, 1000);
                match i {
                    0 => self.edit.crop_x = v,
                    1 => self.edit.crop_y = v,
                    2 => self.edit.crop_w = v,
                    _ => self.edit.crop_h = v,
                }
            } else {
                let (ch, kind) = ((i - 4) / 3, (i - 4) % 3);
                let v = match kind {
                    0 => v.clamp(0, 254),
                    1 => v.clamp(1, 255),
                    _ => v.clamp(10, 5000),
                };
                set_channel_val(&mut self.edit.levels, ch, kind, v);
            }
        }
        self.resync = true;
        if self.edit != before {
            self.commit(cx);
        }
        cx.notify();
    }

    fn apply_marker(&mut self, ch: usize, marker: u8, val: f32, cx: &mut Context<Self>) {
        let lv = &mut self.edit.levels;
        let (black, white, _) = channel_vals(lv, ch);
        match marker {
            0 => set_channel_val(lv, ch, 0, (val.round() as i32).clamp(0, white - 1)),
            1 => set_channel_val(lv, ch, 1, (val.round() as i32).clamp(black + 1, 255)),
            _ => {
                let span = (white - black).max(1) as f32;
                let t = ((val - black as f32) / span).clamp(0.01, 0.99);
                let gamma = (0.5f32.ln() / t.ln()).clamp(0.01, 5.0);
                set_channel_val(lv, ch, 2, (gamma * 1000.0).round() as i32);
            }
        }
        self.resync = true;
        self.commit_soon(cx);
        cx.notify();
    }

    fn auto_levels(&mut self, cx: &mut Context<Self>) {
        let cached = self.small.clone();
        let source = self.source();
        let generation = self.hist_gen;
        let work = cx.background_executor().spawn(async move {
            let img = match cached {
                Some(i) => i,
                None => Arc::new(load_small(&source?)?),
            };
            Some(pichouse::edit::auto_levels(&img, 0.005))
        });
        cx.spawn(async move |this, cx| {
            let res = work.await;
            let _ = this.update(cx, |t, cx| {
                if t.hist_gen != generation {
                    return;
                }
                match res {
                    Some(levels) => {
                        t.edit.levels = levels;
                        t.resync = true;
                        t.commit(cx);
                        cx.notify();
                    }
                    None => log::warn!("edit: could not read the image for auto levels"),
                }
            });
        })
        .detach();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        let id = self.photo.as_ref().map(|p| p.id).unwrap_or(0);
        self.edit = PhotoEdit { photo_id: id, ..Default::default() };
        self.selected_preset = None;
        self.resync = true;
        self.commit(cx);
        cx.notify();
    }

    fn select_preset(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(p) = self.presets.iter().find(|p| p.id == id) else { return };
        self.edit.levels = p.levels;
        self.selected_preset = Some(id);
        self.resync = true;
        self.commit(cx);
        cx.notify();
    }

    fn delete_preset(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected_preset.take() else { return };
        if let Err(e) = self.shared.lib.delete_level_preset(id) {
            log::warn!("edit: delete preset failed: {e}");
        }
        self.presets = self.shared.lib.level_presets().unwrap_or_default();
        cx.notify();
    }

    fn apply_to_folder(&mut self, cx: &mut Context<Self>) {
        let Some(photo) = self.photo.clone() else { return };
        let levels = self.edit.levels;
        let shared = self.shared.clone();
        let work = cx.background_executor().spawn(async move {
            let touched = shared
                .lib
                .apply_levels_to_folder(photo.folder_id, &levels)
                .map_err(|e| e.to_string())?;
            for (_, hash) in &touched {
                let _ = shared.gen.invalidate(hash);
            }
            Ok::<i64, String>(photo.id)
        });
        cx.spawn(async move |this, cx| {
            match work.await {
                Ok(id) => {
                    let _ = this.update(cx, |_, cx| cx.emit(EditEvent::Changed(id)));
                }
                Err(e) => log::warn!("edit: apply to folder failed: {e}"),
            }
        })
        .detach();
    }

    fn save_preset_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Preset name"));
        let handle = window.window_handle();
        {
            let weak = weak.clone();
            let app: &mut App = &mut *cx;
            app.subscribe(&input, move |input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    let name = input.read(cx).value().trim().to_string();
                    if save_preset(&weak, &name, cx) {
                        let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                    }
                }
            })
            .detach();
        }
        let first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            if first.replace(false) {
                input.focus_handle(cx).focus(window, cx);
            }
            let ok = {
                let input = input.clone();
                let weak = weak.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let name = input.read(cx).value().trim().to_string();
                    if save_preset(&weak, &name, cx) {
                        window.close_dialog(cx);
                    }
                }
            };
            dialog
                .title("Save levels preset")
                .w(px(380.0))
                .child(div().py_2().child(Input::new(&input)))
                .footer(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("save").primary().label("Save").on_click(ok)),
                )
        });
    }

    /// Push the edit values into the sliders and inputs.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.edit.clone();
        let vals = [e.straighten_mdeg as f32 / 1000.0, e.brightness as f32, e.contrast as f32];
        for (st, v) in self.sliders.iter().zip(vals) {
            st.update(cx, |st, cx| st.set_value(v, window, cx));
        }
        let crop = [e.crop_x, e.crop_y, e.crop_w, e.crop_h];
        for (inp, v) in self.crop_in.iter().zip(crop) {
            inp.update(cx, |st, cx| st.set_value(v.to_string(), window, cx));
        }
        for ch in 0..3 {
            let (b, w, g) = channel_vals(&e.levels, ch);
            for (kind, v) in [b, w, g].into_iter().enumerate() {
                self.lv_in[ch * 3 + kind].update(cx, |st, cx| st.set_value(v.to_string(), window, cx));
            }
        }
    }

    fn histogram_view(&self, ch: usize, cx: &mut Context<Self>) -> Div {
        let (black, white, gamma_m) = channel_vals(&self.edit.levels, ch);
        let mut bars = div().flex().flex_row().items_end().w(px(HIST_W)).h(px(HIST_H)).bg(rgb(0x1e1e1e));
        if let Some(h) = &self.hist {
            let bins = &h[ch];
            let max = bins.iter().copied().max().unwrap_or(1).max(1) as f32;
            let max_log = (1.0 + max).ln();
            let per = 256 / BARS;
            for b in 0..BARS {
                let c = bins[b * per..(b + 1) * per].iter().copied().max().unwrap_or(0) as f32;
                let hh = (1.0 + c).ln() / max_log * HIST_H;
                bars = bars.child(div().w(px(HIST_W / BARS as f32)).h(px(hh)).bg(rgb(CH_COLORS[ch])));
            }
        }
        let gx = gamma_pos(black, white, gamma_m);
        let mut strip = div()
            .relative()
            .w(px(HIST_W))
            .h(px(14.0))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.drag = None;
                    return;
                }
                if let Some(d) = this.drag {
                    let x = f32::from(ev.position.x);
                    let val = (d.start_val + (x - d.start_x) / HIST_W * 255.0).clamp(0.0, 255.0);
                    this.apply_marker(d.ch, d.marker, val, cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _w, _cx| this.drag = None))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _w, _cx| this.drag = None));
        for (marker, pos, color) in [(0u8, black as f32, 0x000000), (1, white as f32, 0xffffff), (2, gx, 0x999999)] {
            strip = strip.child(
                div()
                    .id(SharedString::from(format!("lv-{ch}-{marker}")))
                    .absolute()
                    .top(px(1.0))
                    .left(px(pos / 255.0 * HIST_W - 5.0))
                    .w(px(10.0))
                    .h(px(12.0))
                    .rounded_sm()
                    .bg(rgb(color))
                    .border_1()
                    .border_color(rgb(0xcccccc))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _w, _cx| {
                            this.drag = Some(Drag {
                                ch,
                                marker,
                                start_x: f32::from(ev.position.x),
                                start_val: pos,
                            });
                        }),
                    ),
            );
        }
        let inputs = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .text_xs()
            .child("blk")
            .child(s::field(&self.lv_in[ch * 3], 56.0))
            .child("wht")
            .child(s::field(&self.lv_in[ch * 3 + 1], 56.0))
            .child("γ‰")
            .child(s::field(&self.lv_in[ch * 3 + 2], 64.0));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_sm().child(CH_NAMES[ch]))
            .child(bars)
            .child(strip)
            .child(inputs)
    }

    fn slider_row(&self, label: &str, value: String, idx: usize) -> Div {
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .text_sm()
                    .child(label.to_string())
                    .child(div().text_color(rgb(0x888888)).child(value)),
            )
            .child(Slider::new(&self.sliders[idx]).horizontal())
    }
}

fn save_preset(weak: &WeakEntity<EditPanel>, name: &str, cx: &mut App) -> bool {
    if name.is_empty() {
        return false;
    }
    let _ = weak.update(cx, |t, cx| {
        match t.shared.lib.save_level_preset(name, &t.edit.levels) {
            Ok(id) => {
                t.presets = t.shared.lib.level_presets().unwrap_or_default();
                t.selected_preset = Some(id);
            }
            Err(e) => log::warn!("edit: save preset failed: {e}"),
        }
        cx.notify();
    });
    true
}

impl Render for EditPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.resync {
            self.resync = false;
            self.sync(window, cx);
        }
        let root = div()
            .id("edit-scroll")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .text_color(rgb(0xdddddd));
        let Some(photo) = self.photo.clone() else {
            return root.child(s::hint("Open a photo to edit it."));
        };
        let e = self.edit.clone();

        let flips = div()
            .flex()
            .flex_row()
            .gap_4()
            .child(s::checkbox("flip-h", "Flip H", e.flip_h, cx.listener(|this, v: &bool, _w, cx| {
                this.edit.flip_h = *v;
                this.commit(cx);
                cx.notify();
            })))
            .child(s::checkbox("flip-v", "Flip V", e.flip_v, cx.listener(|this, v: &bool, _w, cx| {
                this.edit.flip_v = *v;
                this.commit(cx);
                cx.notify();
            })));

        let crop_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .text_xs()
            .child("x")
            .child(s::field(&self.crop_in[0], 52.0))
            .child("y")
            .child(s::field(&self.crop_in[1], 52.0))
            .child("w")
            .child(s::field(&self.crop_in[2], 52.0))
            .child("h")
            .child(s::field(&self.crop_in[3], 52.0));
        let crop_toggle = s::checkbox(
            "crop-drag",
            "Crop by dragging on the image",
            self.crop_on,
            cx.listener(|this, v: &bool, _w, cx| {
                this.crop_on = *v;
                let e = &this.edit;
                cx.emit(EditEvent::CropMode(*v, (e.crop_x, e.crop_y, e.crop_w, e.crop_h)));
                cx.notify();
            }),
        );

        let mut presets = div().flex().flex_col().max_h(px(120.0)).overflow_hidden();
        for p in &self.presets {
            let id = p.id;
            let sel = self.selected_preset == Some(id);
            presets = presets.child(
                div()
                    .id(SharedString::from(format!("preset-{id}")))
                    .px_2()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .bg(if sel { rgb(0x2f4f7f) } else { rgb(0x202024) })
                    .hover(|d| d.bg(rgb(0x2c2c33)))
                    .on_click(cx.listener(move |this, _, _w, cx| this.select_preset(id, cx)))
                    .child(p.name.clone()),
            );
        }
        if self.presets.is_empty() {
            presets = presets.child(s::hint("No presets saved."));
        }

        let export_photo = photo.clone();
        root.child(
            s::pane()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Edit"))
                .child(flips)
                .child(self.slider_row("Straighten (°)", format!("{:.1}", e.straighten_mdeg as f32 / 1000.0), 0))
                .child(self.slider_row("Brightness", e.brightness.to_string(), 1))
                .child(self.slider_row("Contrast", e.contrast.to_string(), 2))
                .child(s::section("Crop (per-mille, 0 = no crop)"))
                .child(crop_row)
                .child(crop_toggle)
                .child(s::section("Color levels"))
                .child(s::hint("Drag the markers under each histogram."))
                .child(self.histogram_view(0, cx))
                .child(self.histogram_view(1, cx))
                .child(self.histogram_view(2, cx))
                .child(s::button("auto-levels", "Auto levels (from histogram)", cx.listener(|this, _: &ClickEvent, _w, cx| {
                    this.auto_levels(cx);
                })))
                .child(s::section("Levels presets"))
                .child(presets)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(s::button("preset-save", "Save…", cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.save_preset_dialog(window, cx);
                        })))
                        .child(s::button("preset-del", "Delete", cx.listener(|this, _: &ClickEvent, _w, cx| {
                            this.delete_preset(cx);
                        })))
                        .child(s::button("preset-folder", "Apply to folder", cx.listener(|this, _: &ClickEvent, _w, cx| {
                            this.apply_to_folder(cx);
                        }))),
                )
                .child(s::section(""))
                .child(s::checkbox("view-orig", "View original", self.show_orig, cx.listener(|this, v: &bool, _w, cx| {
                    this.show_orig = *v;
                    cx.emit(EditEvent::ShowOriginal(*v));
                    cx.notify();
                })))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(s::button("revert", "Revert all", cx.listener(|this, _: &ClickEvent, _w, cx| {
                            this.revert(cx);
                        })))
                        .child(s::button("export", "Export copy…", cx.listener(move |_this, _: &ClickEvent, _w, cx| {
                            cx.emit(EditEvent::Export(export_photo.clone()));
                        }))),
                ),
        )
    }
}
