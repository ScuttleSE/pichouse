//! Record the order of GPUI paint calls in the center panel at debug level.
use super::Timing;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::cell::RefCell;
use std::fmt::Write;
use std::sync::{atomic::Ordering, Arc, Weak};
use std::time::{Duration, Instant};

pub(crate) enum Item {
    Panel,
    Label(&'static str),
    Poster(i64, usize),
    Frame(usize, Duration),
}

#[derive(Default)]
struct Pass {
    number: u64,
    timing: Weak<Timing>,
    items: String,
}

thread_local! {
    static PASS: RefCell<Pass> = RefCell::default();
}

pub(super) fn select(timing: &Arc<Timing>, file: i64) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    PASS.with_borrow_mut(|pass| {
        log::debug!(
            "video-paint session={} file={file} previous-pass={}{}",
            timing.session,
            pass.number,
            pass.items
        );
        pass.timing = Arc::downgrade(timing);
    });
}

fn record(item: &Item) {
    PASS.with_borrow_mut(|pass| {
        let text = &mut pass.items;
        text.push_str(" > ");
        match item {
            Item::Label(name) => text.push_str(name),
            Item::Poster(file, image) => {
                let _ = write!(text, "poster file={file} image={image}");
            }
            Item::Frame(image, pts) => {
                let _ = write!(text, "frame image={image} pts={pts:?}");
            }
            Item::Panel => unreachable!(),
        }
    });
}

// A div paints its background before its first child.
pub(crate) fn marker(name: &'static str) -> impl IntoElement {
    canvas(|_, _, _| (), move |_, _, _, _| record(&Item::Label(name)))
        .absolute()
        .inset_0()
}

pub(crate) fn observe(child: impl IntoElement, item: Item) -> AnyElement {
    let child = child.into_any_element();
    if !log::log_enabled!(log::Level::Debug) {
        return child;
    }
    Observed { child, item }.into_any_element()
}

struct Observed {
    child: AnyElement,
    item: Item,
}

impl Element for Observed {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if !matches!(self.item, Item::Panel) {
            let visible = bounds.intersect(&window.content_mask().bounds);
            self.child.paint(window, cx);
            if visible.size.width > px(0.) && visible.size.height > px(0.) {
                record(&self.item);
            }
            return;
        }

        // Save the previous pass even when the user has yet to select a video.
        let timing = PASS.with_borrow_mut(|pass| {
            pass.number += 1;
            pass.items.clear();
            pass.timing
                .upgrade()
                .filter(|t| t.paints.load(Ordering::Relaxed) < 5)
        });
        let start = Instant::now();
        self.child.paint(window, cx);
        if let Some(t) = timing {
            PASS.with_borrow(|pass| {
                log::debug!(
                    "video-paint session={} pass={} +{:.2}..{:.2}ms{}",
                    t.session,
                    pass.number,
                    start.duration_since(t.start).as_secs_f64() * 1000.,
                    t.start.elapsed().as_secs_f64() * 1000.,
                    pass.items
                );
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{record, Duration, Item, PASS};

    #[test]
    fn paints_keep_their_order_and_image_source() {
        record(&Item::Label("grid"));
        record(&Item::Poster(7, 18));
        record(&Item::Label("viewer background"));
        record(&Item::Label("black background"));
        record(&Item::Frame(19, Duration::from_millis(66)));
        PASS.with_borrow_mut(|pass| {
            assert_eq!(pass.items, " > grid > poster file=7 image=18 > viewer background > black background > frame image=19 pts=66ms");
            pass.items.clear();
        });
    }
}
