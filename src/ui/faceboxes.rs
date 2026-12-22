//! Face boxes for the grid cells and the viewer.

use std::collections::HashMap;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::Library;

/// One face box. The coordinates are per-mille of the oriented image.
#[derive(Clone, Debug)]
pub struct FaceBox {
    /// The face id, or 0 for an ignored face.
    pub id: i64,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// The person id or the character id, or 0.
    pub owner: i64,
    pub cluster: i64,
    pub style: bool,
    pub ignored: bool,
}

/// Which face tables to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Human,
    Style,
    Both,
}

/// Load the face boxes of the photos, keyed by photo id. The query runs in
/// chunks to stay below the SQLite variable limit.
pub fn load(lib: &Library, ids: &[i64], kind: Kind) -> HashMap<i64, Vec<FaceBox>> {
    let mut map: HashMap<i64, Vec<FaceBox>> = HashMap::new();
    for chunk in ids.chunks(900) {
        if kind != Kind::Style {
            for f in lib.faces_for_photos(chunk).unwrap_or_default() {
                map.entry(f.photo_id).or_default().push(FaceBox {
                    id: f.id,
                    x: f.bbox_x,
                    y: f.bbox_y,
                    w: f.bbox_w,
                    h: f.bbox_h,
                    owner: f.person_id,
                    cluster: f.cluster_id,
                    style: false,
                    ignored: false,
                });
            }
        }
        if kind != Kind::Human {
            for f in lib.style_faces_for_photos(chunk).unwrap_or_default() {
                map.entry(f.photo_id).or_default().push(FaceBox {
                    id: f.id,
                    x: f.bbox_x,
                    y: f.bbox_y,
                    w: f.bbox_w,
                    h: f.bbox_h,
                    owner: f.character_id,
                    cluster: f.cluster_id,
                    style: true,
                    ignored: false,
                });
            }
        }
        for style in [false, true] {
            if (style && kind == Kind::Human) || (!style && kind == Kind::Style) {
                continue;
            }
            for (pid, x, y, w, h) in lib.ignored_boxes_for_photos(chunk, style).unwrap_or_default() {
                map.entry(pid).or_default().push(FaceBox {
                    id: 0,
                    x,
                    y,
                    w,
                    h,
                    owner: 0,
                    cluster: 0,
                    style,
                    ignored: true,
                });
            }
        }
    }
    map
}

/// The rectangle of an image of `iw` x `ih` pixels fitted in a box of
/// `bw` x `bh` pixels: (left, top, width, height).
pub fn fit(iw: f32, ih: f32, bw: f32, bh: f32) -> (f32, f32, f32, f32) {
    if iw <= 0.0 || ih <= 0.0 {
        return (0.0, 0.0, bw, bh);
    }
    let s = (bw / iw).min(bh / ih);
    let (w, h) = (iw * s, ih * s);
    ((bw - w) / 2.0, (bh - h) / 2.0, w, h)
}

/// The color of a box: green for an owner, yellow for no owner, grey for
/// an ignored face.
pub fn color(b: &FaceBox) -> Rgba {
    if b.ignored {
        rgb(0x888888)
    } else if b.owner != 0 {
        rgb(0x33cc55)
    } else {
        rgb(0xe6c619)
    }
}

/// A box element inside an image rectangle (left, top, width, height).
/// A stylised box draws dashed. A `thick` box draws with a wider line.
pub fn element(b: &FaceBox, rect: (f32, f32, f32, f32), thick: bool) -> Div {
    let (l, t, w, h) = rect;
    let d = div()
        .absolute()
        .left(px(l + b.x as f32 / 1000.0 * w))
        .top(px(t + b.y as f32 / 1000.0 * h))
        .w(px((b.w as f32 / 1000.0 * w).max(2.0)))
        .h(px((b.h as f32 / 1000.0 * h).max(2.0)))
        .border_color(color(b));
    let d = if thick { d.border_3() } else { d.border_1() };
    if b.style {
        d.border_dashed()
    } else {
        d
    }
}
