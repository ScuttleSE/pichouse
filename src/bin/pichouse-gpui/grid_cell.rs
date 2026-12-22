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
    focus: Option<Focus>,
    cfg: &CellCfg,
    a: f32,
    key: usize,
) -> AnyElement {
    let whole = |image: &Arc<RenderImage>| img(image.clone()).size_full().object_fit(ObjectFit::Contain);
    if !cfg.crop {
        return whole(image).into_any_element();
    }
    let cropped: AnyElement = match focus {
        Some(f) => {
            let size = image.size(0);
            let (iw, ih) = (size.width.0 as f32, size.height.0 as f32);
            if iw > 0.0 && ih > 0.0 {
                let (x, y, w, h) = crop_rect(iw, ih, a, Some(f));
                div()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(
                        img(image.clone())
                            .absolute()
                            .left(px(x))
                            .top(px(y))
                            .w(px(w))
                            .h(px(h))
                            .object_fit(ObjectFit::Fill),
                    )
                    .into_any_element()
            } else {
                img(image.clone()).size_full().object_fit(ObjectFit::Cover).into_any_element()
            }
        }
        None => img(image.clone()).size_full().object_fit(ObjectFit::Cover).into_any_element(),
    };
    // The whole photo is the bottom layer. The crop is the top layer. On
    // hover the top layer turns transparent, so the whole photo shows. GPUI
    // group hover does this without a redraw of the grid.
    let _ = key;
    div()
        .size_full()
        .relative()
        .child(whole(image))
        .child(
            div()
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
