//! The settings window: a pane list on the left, the active pane on the right.
//! Each pane is its own file (`settings_*.rs`). Each pane writes a setting to
//! the DB when the user changes a control. The window has no Save button.

use std::sync::Arc;

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::Shared;

/// Events that a pane sends. The settings window sends them on to `Root`.
#[derive(Clone, Debug)]
pub enum SettingsEvent {
    /// A grid display key changed (`grid.*`, `tag.*`, `scroll.*`).
    GridChanged,
    SortChanged,
    /// A key that `Prefs` holds changed (thumbnail sizes, New Files age).
    PrefsChanged,
    /// Library folders or the data location changed.
    LibraryChanged,
    /// Show a message in the main status bar.
    Status(String),
    /// Start a face or character job. The root runs it.
    FaceJob(FaceJob),
    /// Make the missing thumbnails of all folders under a library root.
    /// `after_reconcile` waits for the next reconcile first (a new root).
    EnrichRoot { path: String, after_reconcile: bool },
    /// Refresh the PTR database.
    PtrRefresh,
    /// Move the PTR database file to this path.
    PtrMove(std::path::PathBuf),
    /// Test an Immich connection: base URL and API key.
    ImmichTest(String, String),
}

#[derive(Clone, Copy, Debug)]
pub enum FaceJob {
    Download,
    Scan,
    Regroup,
    StyleDownload,
    StyleScan,
    StyleRegroup,
    StyleFullRegroup,
}

pub struct SettingsWindow {
    panes: Vec<(&'static str, AnyView)>,
    active: usize,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsWindow {}

impl SettingsWindow {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut panes: Vec<(&'static str, AnyView)> = Vec::new();
        let mut subs = Vec::new();
        macro_rules! pane {
            ($title:expr, $ty:path) => {{
                let e = cx.new(|cx| <$ty>::new(shared.clone(), window, cx));
                subs.push(cx.subscribe(&e, |_, _, ev: &SettingsEvent, cx| cx.emit(ev.clone())));
                panes.push(($title, e.into()));
            }};
        }
        pane!("Library Folders", crate::settings_folders::FoldersPane);
        pane!("Thumbnails", crate::settings_thumbs::ThumbsPane);
        pane!("Slideshow", crate::settings_slideshow::SlideshowPane);
        pane!("Appearance", crate::settings_appearance::AppearancePane);
        pane!("Tagging", crate::settings_tagging::TaggingPane);
        pane!("Immich", crate::settings_immich::ImmichPane);
        pane!("Faces", crate::settings_faces::FacesPane);
        pane!("Characters", crate::settings_characters::CharactersPane);
        pane!("PTR", crate::settings_ptr::PtrPane);
        pane!("Data Location", crate::settings_storage::StoragePane);
        pane!("Shortcuts", crate::settings_shortcuts::ShortcutsPane);
        SettingsWindow { panes, active: 0, _subs: subs }
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .w(px(180.0))
            .flex_none()
            .h_full()
            .py_2()
            .bg(rgb(0x202024))
            .border_r_1()
            .border_color(rgb(0x303036))
            .flex()
            .flex_col();
        for (i, (title, _)) in self.panes.iter().enumerate() {
            let on = i == self.active;
            list = list.child(
                div()
                    .id(("pane", i))
                    .px_3()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!on, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active = i;
                        cx.notify();
                    }))
                    .child(*title),
            );
        }
        let body = self.panes[self.active].1.clone();
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(0x1c1c1f))
            .text_color(rgb(0xdddddd))
            .child(list)
            .child(
                div()
                    .id("pane-body")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .p_4()
                    .child(body),
            )
    }
}

/// Open the settings window. The caller subscribes to the returned entity.
pub fn open(
    shared: Arc<Shared>,
    cx: &mut App,
) -> Task<Result<(AnyWindowHandle, Entity<SettingsWindow>)>> {
    let bounds = Bounds::centered(None, size(px(820.0), px(600.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some("Settings".into()), ..Default::default() }),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| SettingsWindow::new(shared, window, cx))
    })
}

// ---- Helpers for the panes ----

/// Read a setting. Return `default` when the key is missing or the read fails.
pub fn get_str(shared: &Shared, key: &str, default: &str) -> String {
    shared.lib.get_setting(key, default).unwrap_or_else(|_| default.to_string())
}

/// Read a "1"/"0" setting.
pub fn get_bool(shared: &Shared, key: &str, default: bool) -> bool {
    get_str(shared, key, if default { "1" } else { "0" }) == "1"
}

/// Read a number setting. Return `default` when the value does not parse.
pub fn get_num<T: std::str::FromStr + ToString>(shared: &Shared, key: &str, default: T) -> T {
    get_str(shared, key, &default.to_string()).trim().parse().unwrap_or(default)
}

/// Write a setting. Log a failure.
pub fn set_str(shared: &Shared, key: &str, value: &str) {
    if let Err(e) = shared.lib.set_setting(key, value) {
        log::warn!("settings: cannot write {key}: {e}");
    }
}

pub fn set_bool(shared: &Shared, key: &str, value: bool) {
    set_str(shared, key, if value { "1" } else { "0" });
}

/// A pane: a column with a gap.
pub fn pane() -> Div {
    div().flex().flex_col().gap_3()
}

/// A section title with a line above it.
pub fn section(title: impl Into<SharedString>) -> Div {
    div()
        .pt_2()
        .border_t_1()
        .border_color(rgb(0x303036))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}

/// Muted help text.
pub fn hint(text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(rgb(0x888888)).child(text.into())
}

/// A row: a fixed-width label, then the control.
pub fn row(label: impl Into<SharedString>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(div().w(px(200.0)).flex_none().text_sm().child(label.into()))
        .child(control)
}

/// A push button.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_sm()
        .text_sm()
        .cursor_pointer()
        .bg(rgb(0x2c2c33))
        .border_1()
        .border_color(rgb(0x303036))
        .hover(|d| d.bg(rgb(0x3a3a44)))
        .on_click(on_click)
        .child(label.into())
}

/// A checkbox that writes a "1"/"0" setting. The pane keeps `checked` in a
/// field and sets the field in `on_change`, so the box redraws.
pub fn checkbox(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Checkbox {
    Checkbox::new(id).label(label.into()).checked(checked).on_click(on_change)
}

/// A text field bound to one setting key. The field writes the key on Enter
/// and on focus loss. `check` turns the text into the stored value, or returns
/// `None` to reject it. A rejected value puts the stored value back. `ev` is
/// sent after a write.
pub fn bound_input<V: EventEmitter<SettingsEvent> + 'static>(
    shared: &Arc<Shared>,
    key: &'static str,
    default: &str,
    check: impl Fn(&str) -> Option<String> + 'static,
    ev: Option<SettingsEvent>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> (Entity<InputState>, Subscription) {
    let initial = get_str(shared, key, default);
    let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
    let shared = shared.clone();
    let sub = cx.subscribe_in(&input, window, move |_, state, e: &InputEvent, window, cx| {
        if !matches!(e, InputEvent::PressEnter { .. } | InputEvent::Blur) {
            return;
        }
        let text = state.read(cx).value().to_string();
        let old = get_str(&shared, key, "");
        match check(&text) {
            Some(v) if v == old => {}
            Some(v) => {
                set_str(&shared, key, &v);
                if v != text {
                    state.update(cx, |s, cx| s.set_value(v, window, cx));
                }
                if let Some(ev) = ev.clone() {
                    cx.emit(ev);
                }
            }
            None => state.update(cx, |s, cx| s.set_value(old, window, cx)),
        }
    });
    (input, sub)
}

/// A `check` for `bound_input`: an integer in `lo..=hi`, clamped.
pub fn int_range(lo: i64, hi: i64) -> impl Fn(&str) -> Option<String> {
    move |s| s.trim().parse::<i64>().ok().map(|v| v.clamp(lo, hi).to_string())
}

/// The rendered field for an input entity, at a fixed width.
pub fn field(input: &Entity<InputState>, width: f32) -> Div {
    div().w(px(width)).child(Input::new(input))
}
