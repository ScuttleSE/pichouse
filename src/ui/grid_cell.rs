//! Grid cell parts: the cell settings, the tag icon, and the cropped thumbnail.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::tags::TagState;
use pichouse::db::Library;
use pichouse::prefs::{
    KEY_GRID_CELL_MARGIN, KEY_GRID_CROP, KEY_GRID_HOVER_FADE, KEY_TAG_ICON_MODE, KEY_TAG_ICON_SHAPE,
};

/// A focus box in per-mille of the photo: x, y, w, h.
pub type Focus = (i32, i32, i32, i32);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IconMode {
    Auto,
    Hover,
    Always,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IconShape {
    Tag,
    Dot,
    Hash,
}

#[derive(Clone, Copy)]
pub struct CellCfg {
    pub crop: bool,
    pub hover_fade: bool,
    pub margin: f32,
    pub mode: IconMode,
    pub shape: IconShape,
}

impl CellCfg {
    pub fn load(lib: &Library) -> CellCfg {
        let get = |k: &str, d: &str| lib.get_setting(k, d).unwrap_or_else(|_| d.to_string());
        CellCfg {
            crop: get(KEY_GRID_CROP, "1") != "0",
            hover_fade: get(KEY_GRID_HOVER_FADE, "1") != "0",
            margin: get(KEY_GRID_CELL_MARGIN, "2").parse::<f32>().unwrap_or(2.0).clamp(0.0, 24.0),
            mode: match get(KEY_TAG_ICON_MODE, "auto").as_str() {
                "hover" => IconMode::Hover,
                "always" => IconMode::Always,
                "off" => IconMode::Off,
                _ => IconMode::Auto,
            },
            shape: match get(KEY_TAG_ICON_SHAPE, "tag").as_str() {
                "dot" => IconShape::Dot,
                "hash" => IconShape::Hash,
                _ => IconShape::Tag,
            },
        }
    }
}

/// The icon color and the tooltip text for a tag state.
fn style(state: Option<TagState>) -> (Rgba, &'static str) {
    match state {
        None => (rgb(0x6a6a70), "No tags. Click to add tags."),
        Some(TagState::AiOnly) => (rgb(0x7399d9), "AI tags only. Click to see them."),
        Some(TagState::PtrOnly) => (rgb(0xb08a4f), "PTR tags only. Click to see them."),
        Some(TagState::User) => (rgb(0xffffff), "Tagged. Click to see the tags."),
    }
}

/// True when the icon shows for this state and hover.
/// The group name of a grid cell, for hover styles.
pub const CELL_GROUP: &str = "thumb-cell";

pub(crate) fn duration_label(ms: Option<i64>) -> String {
    let Some(ms) = ms.filter(|v| *v >= 0) else { return "–:––".into() };
    let seconds = (ms / 1000).max(i64::from(ms > 0));
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

pub fn video_badges(ms: Option<i64>, side: f32) -> Div {
    let label = duration_label(ms);
    let narrow = side < 30.0 + label.chars().count() as f32 * 7.0;
    let font = ((side - 8.0) / (label.chars().count() as f32 * 0.63)).clamp(7.0, 12.0);
    let badge = || div().absolute().rounded_sm().bg(rgba(0x09090cdb))
        .px(px(3.0)).text_size(px(font)).line_height(px(font + 3.0)).text_color(rgb(0xffffff));
    div().absolute().inset_0()
        .child(badge().left(px(2.0)).bottom(px(if narrow { font + 6.0 } else { 2.0 })).child("▶"))
        .child(badge().right(px(2.0)).bottom(px(2.0)).child(label))
}

#[cfg(test)]
mod video_tests {
    use super::duration_label;

    #[test]
    fn formats_duration_and_distinguishes_unknown_from_zero() {
        for (ms, text) in [(None, "–:––"), (Some(0), "0:00"), (Some(250), "0:01"),
            (Some(222_000), "3:42"), (Some(3_599_999), "59:59"), (Some(5_076_000), "1:24:36")] {
            assert_eq!(duration_label(ms), text);
        }
    }
}

/// How the tag icon shows: never, always, or only on hover.
pub enum IconShow {
    Never,
    Always,
    Hover,
}

pub fn icon_show(cfg: &CellCfg, state: Option<TagState>) -> IconShow {
    match cfg.mode {
        IconMode::Off => IconShow::Never,
        IconMode::Always => IconShow::Always,
        IconMode::Hover => IconShow::Hover,
        IconMode::Auto if state.is_some() => IconShow::Always,
        IconMode::Auto => IconShow::Hover,
    }
}

/// The tag icon: a tag shape, a dot, or a hash sign. The caller adds the
/// position and the click handler.
pub fn tag_icon(shape: IconShape, state: Option<TagState>) -> Div {
    let (color, _) = style(state);
    let outline = rgba(0x000000b3);
    let base = div().size(px(18.0)).flex().items_center().justify_center();
    match shape {
        IconShape::Dot => base.child(
            div().size(px(11.0)).rounded_full().bg(color).border_1().border_color(outline),
        ),
        IconShape::Hash => base.child(
            div()
                .text_color(color)
                .text_size(px(17.0))
                .font_weight(FontWeight::BOLD)
                .child("#"),
        ),
        IconShape::Tag => base.child(
            div()
                .size(px(13.0))
                .rounded_sm()
                .bg(color)
                .border_1()
                .border_color(outline)
                .flex()
                .justify_end()
                .p(px(2.0))
                .child(div().size(px(3.0)).rounded_full().bg(outline)),
        ),
    }
}

pub fn tooltip(state: Option<TagState>) -> &'static str {
    style(state).1
}

/// The rectangle (x, y, w, h) of the photo in a square area of side `a`, in
/// crop mode. The focus box keeps its center visible when it can.
pub fn crop_rect(iw: f32, ih: f32, a: f32, focus: Option<Focus>) -> (f32, f32, f32, f32) {
    let s = (a / iw).max(a / ih);
    let (dw, dh) = (iw * s, ih * s);
    let (fx, fy) = match focus {
        Some((x, y, w, h)) => (
            (x as f32 + w as f32 / 2.0) / 1000.0 * dw,
            (y as f32 + h as f32 / 2.0) / 1000.0 * dh,
        ),
        None => (dw / 2.0, dh / 2.0),
    };
    let x = (a / 2.0 - fx).clamp((a - dw).min(0.0), 0.0);
    let y = (a / 2.0 - fy).clamp((a - dh).min(0.0), 0.0);
    (x, y, dw, dh)
}

/// The thumbnail content of a cell, `a` pixels wide and high.
///
/// With crop off, the photo shows whole. With crop on, the photo fills the
/// cell. With a focus box, the crop moves to keep the box in view. While the
/// pointer is on the cell, the whole photo shows (a fade in when `fade`).
pub fn thumb(
    image: &Arc<RenderImage>,
    crop: Option<&Arc<RenderImage>>,
    cfg: &CellCfg,
    _a: f32,
    key: usize,
) -> AnyElement {
    let whole = |image: &Arc<RenderImage>| img(image.clone()).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Contain);
    if !cfg.crop {
        return whole(image).into_any_element();
    }
    let cropped: AnyElement = match crop {
        Some(c) => img(c.clone()).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Fill).into_any_element(),
        None => img(image.clone()).size_full().aspect_ratio(1.0).object_fit(ObjectFit::Cover).into_any_element(),
    };
    // The whole photo is the bottom layer. The crop is the top layer. On
    // hover the top layer turns transparent, so the whole photo shows. GPUI
    // group hover does this without a redraw of the grid.
    div()
        .size_full()
        .relative()
        .child(whole(image))
        .child(
            // The id is required. GPUI redraws on a group hover change only
            // for an element with an id.
            div()
                .id(("crop", key))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .overflow_hidden()
                .bg(rgb(0x26262b))
                .group_hover(CELL_GROUP, |s| s.opacity(0.0))
                .child(cropped),
        )
        .into_any_element()
}

/// Cut a square out of a thumbnail. The square keeps the center of the focus
/// box in view when it can. The pixels stay in BGRA order.
pub fn make_crop(image: &RenderImage, focus: Focus) -> Option<Arc<RenderImage>> {
    let size = image.size(0);
    let (w, h) = (size.width.0 as u32, size.height.0 as u32);
    let bytes = image.as_bytes(0)?;
    if w == 0 || h == 0 || bytes.len() < (w * h * 4) as usize {
        return None;
    }
    let side = w.min(h);
    let (fx, fy, fw, fh) = focus;
    let cx = ((fx as f32 + fw as f32 / 2.0) / 1000.0 * w as f32) as i64;
    let cy = ((fy as f32 + fh as f32 / 2.0) / 1000.0 * h as f32) as i64;
    let x0 = (cx - side as i64 / 2).clamp(0, (w - side) as i64) as u32;
    let y0 = (cy - side as i64 / 2).clamp(0, (h - side) as i64) as u32;
    let mut out = Vec::with_capacity((side * side * 4) as usize);
    for y in y0..y0 + side {
        let start = ((y * w + x0) * 4) as usize;
        out.extend_from_slice(&bytes[start..start + (side * 4) as usize]);
    }
    let buf = image::RgbaImage::from_raw(side, side, out)?;
    let frames: smallvec::SmallVec<[image::Frame; 1]> =
        smallvec::SmallVec::from_elem(image::Frame::new(buf), 1);
    Some(Arc::new(RenderImage::new(frames)))
}

/// The green face badge in the bottom right corner of a face-scanned cell.
pub fn face_badge() -> Div {
    div()
        .absolute()
        .bottom(px(3.0))
        .right(px(3.0))
        .size(px(14.0))
        .rounded_full()
        .bg(rgba(0x33bf4cf2))
        .border_1()
        .border_color(rgba(0x00000099))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(10.0))
        .line_height(px(10.0))
        .text_color(rgb(0x00330d))
        .child("☺")
}

/// The badge in the top left corner of a video cell matched to Stash
/// metadata (see the "Stash metadata backfill" milestone).
pub fn stash_badge(fans: bool) -> Div {
    div()
        .absolute()
        .top(px(3.0))
        .left(px(3.0))
        .size(px(14.0))
        .rounded_full()
        .bg(rgba(if fans { 0xc45109f2 } else { 0x7c3aedf2 }))
        .border_1()
        .border_color(rgba(0x00000099))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(9.0))
        .line_height(px(9.0))
        .text_color(rgb(0xffffff))
        .child(if fans { "F" } else { "S" })
}

/// Share the small fingerprint image across all visible videos.
pub fn fingerprint_badge(matched: bool) -> Div {
    thread_local! {
        static PRINT: Arc<RenderImage> = {
            let ridges = [
                "...#####...",
                "..#.....#..",
                ".#..###..#.",
                "#..#...#..#",
                "#.#..#..#.#",
                "..#.#.#.#.#",
                "#.#.#.#.#..",
                "#...#.#..#.",
                ".###..#..#.",
                ".....#.#...",
                "...##...#..",
            ];
            let pixels = image::RgbaImage::from_fn(11, 11, |x, y| {
                if ridges[y as usize].as_bytes()[x as usize] == b'#' {
                    image::Rgba([255; 4])
                } else {
                    image::Rgba([0; 4])
                }
            });
            Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(pixels)]))
        };
    }
    div().absolute().top(px(3.0)).left(px(if matched { 19.0 } else { 3.0 }))
        .size(px(15.0)).rounded_full().bg(rgb(0x006f78))
        .border_1().border_color(rgba(0x00000099))
        .flex().items_center().justify_center()
        .child(img(PRINT.with(Arc::clone)).size(px(11.0)))
}
