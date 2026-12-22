//! The grid cell tooltip. It shows the file name. While the user holds
//! Shift, it adds one parent folder per step interval. It stops at the
//! library root folder.

use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::Shared;

/// The poll interval of the Shift state while the tooltip shows.
const POLL: Duration = Duration::from_millis(100);
const DEFAULT_STEP_MS: u64 = 1000;

pub struct PathTip {
    path: String,
    roots: Vec<String>,
    step: Duration,
    shift_start: Option<Instant>,
    depth: usize,
    _poll: Task<()>,
}

/// Build the tooltip view for a photo path.
pub fn build(shared: &Shared, path: String, window: &mut Window, cx: &mut App) -> AnyView {
    let lib = &shared.lib;
    let step_ms = lib
        .get_setting(pichouse::prefs::KEY_TOOLTIP_PATH_STEP_MS, "")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_STEP_MS)
        .max(100);
    let roots: Vec<String> = lib.library_folders().unwrap_or_default().into_iter().map(|r| r.path).collect();
    cx.new(|cx| {
        let poll = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(POLL).await;
            let ok = this.update_in(cx, |t: &mut PathTip, window, cx| t.update_depth(window.modifiers().shift, cx));
            if ok.is_err() {
                break;
            }
        });
        let mut t = PathTip {
            path,
            roots,
            step: Duration::from_millis(step_ms),
            shift_start: None,
            depth: 0,
            _poll: poll,
        };
        t.update_depth(window.modifiers().shift, cx);
        t
    })
    .into()
}

impl PathTip {
    fn update_depth(&mut self, shift: bool, cx: &mut Context<Self>) {
        let depth = if shift {
            let start = *self.shift_start.get_or_insert_with(Instant::now);
            1 + (start.elapsed().as_millis() / self.step.as_millis()) as usize
        } else {
            self.shift_start = None;
            0
        };
        if depth != self.depth {
            self.depth = depth;
            cx.notify();
        }
    }
}

impl Render for PathTip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(0x202024))
            .border_1()
            .border_color(rgb(0x303036))
            .text_sm()
            .text_color(rgb(0xdddddd))
            .child(path_text(&self.path, &self.roots, self.depth))
    }
}

/// The file name plus `depth` parent folders. The parents stop at the
/// library root folder. The root name is included.
pub fn path_text(path: &str, roots: &[String], depth: usize) -> String {
    let p = std::path::Path::new(path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
    if depth == 0 {
        return name;
    }
    let root = roots.iter().filter(|r| p.starts_with(r.as_str())).max_by_key(|r| r.len());
    let mut parts: Vec<String> = Vec::new();
    let mut cur = p.parent();
    while let Some(dir) = cur {
        if parts.len() >= depth {
            break;
        }
        let Some(n) = dir.file_name() else { break };
        parts.push(n.to_string_lossy().into_owned());
        if root.is_some_and(|r| dir == std::path::Path::new(r)) {
            break;
        }
        cur = dir.parent();
    }
    parts.reverse();
    parts.push(name);
    parts.join("/")
}
