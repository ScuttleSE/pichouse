//! Smooth momentum scrolling for the mouse wheel.
//!
//! Each wheel step adds speed. The view continues to move after the wheel
//! stops. The speed decreases exponentially until the view stops. Touchpad
//! events (pixel deltas) go to GPUI with no change.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::scroll::ScrollbarHandle;
use gpui_kit::*;
use pichouse::db::Library;
use pichouse::prefs;

/// The smooth-scroll settings.
#[derive(Clone, Copy, Debug)]
pub struct ScrollCfg {
    /// True to use momentum scrolling.
    pub enabled: bool,
    /// The step size multiplier (0.5 to 3.0).
    pub step: f32,
    /// The glide time constant in seconds (0.1 to 1.0).
    pub glide: f32,
}

impl Default for ScrollCfg {
    fn default() -> Self {
        ScrollCfg { enabled: true, step: 1.0, glide: 0.35 }
    }
}

thread_local! {
    static CFG: Cell<ScrollCfg> = Cell::new(ScrollCfg::default());
}

fn cfg() -> ScrollCfg {
    CFG.with(|c| c.get())
}

/// Load the settings from the library. All views use the new values at once.
pub fn load(lib: &Library) {
    let get = |k: &str, d: &str| lib.get_setting(k, d).unwrap_or_else(|_| d.to_string());
    let def = ScrollCfg::default();
    let c = ScrollCfg {
        enabled: get(prefs::KEY_SCROLL_SMOOTH, "1") != "0",
        step: get(prefs::KEY_SCROLL_STEP, "1.0").parse().unwrap_or(def.step).clamp(0.5, 3.0),
        glide: get(prefs::KEY_SCROLL_GLIDE, "0.35").parse().unwrap_or(def.glide).clamp(0.1, 1.0),
    };
    log::debug!("smoothscroll: {c:?}");
    CFG.with(|x| x.set(c));
}

/// The motion state of one scroll view. Keep one per view.
#[derive(Default)]
pub struct Motion {
    /// The speed in pixels per second. Positive moves down the content.
    velocity: f32,
    /// The scroll distance (positive, from the top) that this module set last.
    last_set: f32,
    last_time: Option<Instant>,
    ticking: bool,
}

pub type MotionRef = Rc<RefCell<Motion>>;

/// The scrolled distance from the top and the maximum distance.
fn position<H: ScrollbarHandle>(h: &H) -> (f32, f32) {
    let view = f32::from(h.viewport_bounds().size.height);
    let content = f32::from(h.content_size().height);
    (-f32::from(h.offset().y), (content - view).max(0.0))
}

fn set_position<H: ScrollbarHandle>(h: &H, y: f32) {
    let x = h.offset().x;
    h.set_offset(point(x, px(-y)));
}

/// An invisible layer that catches mouse wheel events over its parent and
/// scrolls `handle` with momentum. Put it as the last child of a
/// `relative()` box that holds the scroll view.
pub fn layer<H: ScrollbarHandle + Clone>(motion: &MotionRef, handle: &H) -> impl IntoElement {
    let motion = motion.clone();
    let handle = handle.clone();
    canvas(
        // The hitbox tells if the pointer reaches this view. A dialog or a
        // popup on top blocks it, so the wheel goes to the dialog.
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let motion = motion.clone();
            let handle = handle.clone();
            window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let ScrollDelta::Lines(lines) = ev.delta else { return };
                let c = cfg();
                if !c.enabled || lines.y == 0.0 || ev.modifiers.control {
                    return;
                }
                let (pos, max) = position(&handle);
                if max <= 0.0 {
                    return;
                }
                cx.stop_propagation();
                let page = f32::from(handle.viewport_bounds().size.height);
                // GTK uses page^(2/3) as the wheel step distance.
                let dist = -lines.y * page.powf(2.0 / 3.0) * c.step;
                let mut m = motion.borrow_mut();
                // Other code moved the view. Stop the old motion.
                if m.ticking && (pos - m.last_set).abs() > 1.0 {
                    m.velocity = 0.0;
                }
                // A step in the opposite direction stops the motion first.
                if m.velocity * dist < 0.0 {
                    m.velocity = 0.0;
                }
                // With v(t) = v0 * exp(-t / tau), the total distance is v0 * tau.
                m.velocity += dist / c.glide;
                if !m.ticking {
                    m.ticking = true;
                    m.last_set = pos;
                    m.last_time = None;
                    drop(m);
                    tick(motion.clone(), handle.clone(), window);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Move the view one frame and ask for the next frame.
fn tick<H: ScrollbarHandle + Clone>(motion: MotionRef, handle: H, window: &mut Window) {
    let mut m = motion.borrow_mut();
    let now = Instant::now();
    let dt = m.last_time.map(|t| now.duration_since(t).as_secs_f32().clamp(0.0, 0.1)).unwrap_or(1.0 / 60.0);
    m.last_time = Some(now);
    let (pos, max) = position(&handle);
    if (pos - m.last_set).abs() > 1.0 {
        m.velocity = 0.0;
        m.ticking = false;
        return;
    }
    let tau = cfg().glide;
    // Exact integral of the decay over dt.
    let decay = (-dt / tau).exp();
    let moved = m.velocity * tau * (1.0 - decay);
    m.velocity *= decay;
    let target = (m.last_set + moved).clamp(0.0, max);
    m.last_set = target;
    set_position(&handle, target);
    window.refresh();
    if m.velocity.abs() < 5.0 || target <= 0.0 || target >= max {
        m.velocity = 0.0;
        m.ticking = false;
        return;
    }
    drop(m);
    window.on_next_frame(move |window, _| tick(motion, handle, window));
}
