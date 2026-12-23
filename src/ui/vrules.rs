//! Rules editor for a virtual album.
//!
//! The user picks an AND/OR match mode and a list of conditions (tag, date
//! from, date to, filename, path, folder, person, character). Person and
//! character pick from a menu of known names. Optional rule groups combine a
//! subset of conditions with their own AND/OR mode as one term of the top
//! level match. Groups do not nest. Saving replaces the stored rules, groups,
//! and match mode.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::Library;
use pichouse::model::{RuleField, RuleGroup, RuleMatch, RuleOp, VirtualRule};

/// Field choices, in menu order.
const FIELDS: &[(RuleField, &str)] = &[
    (RuleField::Tag, "Has tag"),
    (RuleField::DateFrom, "Date on or after (YYYY-MM-DD)"),
    (RuleField::DateTo, "Date on or before (YYYY-MM-DD)"),
    (RuleField::Filename, "Filename contains"),
    (RuleField::Path, "Path contains"),
    (RuleField::Folder, "Folder id is"),
    (RuleField::Person, "Contains person"),
    (RuleField::Character, "Contains character"),
    (RuleField::MediaType, "Media type is"),
    (RuleField::DurationMin, "Duration at least (seconds)"),
    (RuleField::DurationMax, "Duration at most (seconds)"),
    (RuleField::Resolution, "Video resolution is"),
    (RuleField::VideoCodec, "Video codec is"),
    (RuleField::StashMatched, "Has StashDB metadata"),
    (RuleField::FansMatched, "Has FansDB metadata"),
    (RuleField::StashFingerprint, "Has Stash fingerprint"),
    (RuleField::StashLookup, "StashDB identification status"),
    (RuleField::FansLookup, "FansDB identification status"),
];

/// Everything the editor needs, read in the background.
struct Loaded {
    rules: Vec<VirtualRule>,
    groups: Vec<RuleGroup>,
    mode: RuleMatch,
    persons: Vec<String>,
    characters: Vec<String>,
}

/// One editable rule row.
struct RowState {
    field: RuleField,
    input: Entity<InputState>,
    /// Index into the person or character names, for picker fields.
    choice: Option<usize>,
}

struct GroupState {
    mode: RuleMatch,
    rows: Vec<RowState>,
}

/// Where a row lives: `None` is the top level, `Some(i)` is group `i`.
type Loc = Option<usize>;

struct RulesEditor {
    media_types: Vec<String>,
    stash_matched_options: Vec<String>,
    stash_lookup_options: Vec<String>,
    album_name: String,
    mode: RuleMatch,
    rows: Vec<RowState>,
    groups: Vec<GroupState>,
    persons: Vec<String>,
    characters: Vec<String>,
    error: Option<String>,
}

fn mode_label(m: RuleMatch, short: bool) -> &'static str {
    match (m, short) {
        (RuleMatch::Or, false) => "Match ANY rule (OR)",
        (RuleMatch::And, false) => "Match ALL rules (AND)",
        (RuleMatch::Or, true) => "Match ANY (OR)",
        (RuleMatch::And, true) => "Match ALL (AND)",
    }
}

fn field_label(f: RuleField) -> &'static str {
    FIELDS.iter().find(|(x, _)| *x == f).map(|(_, l)| *l).unwrap_or("")
}

fn placeholder(f: RuleField) -> &'static str {
    match f {
        RuleField::Tag => "Tag name",
        RuleField::DateFrom | RuleField::DateTo => "YYYY-MM-DD",
        RuleField::Folder => "Folder id",
        RuleField::DurationMin | RuleField::DurationMax => "Seconds, e.g. 90.5",
        RuleField::Resolution => "1920x1080",
        RuleField::VideoCodec => "h264, hevc or av1",
        _ => "",
    }
}

impl RulesEditor {
    fn new(data: Loaded, album_name: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut me = RulesEditor {
            media_types: vec!["Photo".into(), "Video".into()],
            stash_matched_options: vec!["Yes".into(), "No".into()],
            stash_lookup_options: ["No lookup recorded", "Matched", "No match", "Rejected", "API error"]
                .into_iter().map(String::from).collect(),
            album_name: album_name.to_string(),
            mode: data.mode,
            rows: Vec::new(),
            groups: Vec::new(),
            persons: data.persons,
            characters: data.characters,
            error: None,
        };
        if data.rules.is_empty() && data.groups.is_empty() {
            let row = me.new_row(None, window, cx);
            me.rows.push(row);
        } else {
            for r in &data.rules {
                let row = me.new_row(Some(r), window, cx);
                me.rows.push(row);
            }
            for g in &data.groups {
                let mut rows = Vec::new();
                for r in &g.rules {
                    rows.push(me.new_row(Some(r), window, cx));
                }
                if rows.is_empty() {
                    rows.push(me.new_row(None, window, cx));
                }
                me.groups.push(GroupState { mode: g.rule_match, rows });
            }
        }
        me
    }

    fn names_for(&self, f: RuleField) -> Option<&Vec<String>> {
        match f {
            RuleField::Person => Some(&self.persons),
            RuleField::MediaType => Some(&self.media_types),
            RuleField::Character => Some(&self.characters),
            RuleField::StashMatched | RuleField::FansMatched | RuleField::StashFingerprint => Some(&self.stash_matched_options),
            RuleField::StashLookup | RuleField::FansLookup => Some(&self.stash_lookup_options),
            _ => None,
        }
    }

    fn new_row(&self, rule: Option<&VirtualRule>, window: &mut Window, cx: &mut Context<Self>) -> RowState {
        let field = rule.map(|r| r.field).unwrap_or(FIELDS[0].0);
        let preset = rule.map(display_value);
        let mut choice = None;
        let mut text = String::new();
        match self.names_for(field) {
            Some(names) => {
                let pos = preset.as_ref().and_then(|v| names.iter().position(|n| n == v));
                choice = pos.or(if names.is_empty() { None } else { Some(0) });
            }
            None => text = preset.unwrap_or_default(),
        }
        let input = make_input(field, &text, window, cx);
        RowState { field, input, choice }
    }

    fn rows_mut(&mut self, loc: Loc) -> &mut Vec<RowState> {
        match loc {
            None => &mut self.rows,
            Some(g) => &mut self.groups[g].rows,
        }
    }

    fn add_row(&mut self, loc: Loc, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.new_row(None, window, cx);
        self.rows_mut(loc).push(row);
        cx.notify();
    }

    fn remove_row(&mut self, loc: Loc, i: usize, cx: &mut Context<Self>) {
        let rows = self.rows_mut(loc);
        if i < rows.len() {
            rows.remove(i);
        }
        cx.notify();
    }

    fn add_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.new_row(None, window, cx);
        self.groups.push(GroupState { mode: RuleMatch::Or, rows: vec![row] });
        cx.notify();
    }

    fn set_field(&mut self, loc: Loc, i: usize, field: RuleField, window: &mut Window, cx: &mut Context<Self>) {
        let has_names = self.names_for(field).map(|n| !n.is_empty());
        let input = make_input(field, "", window, cx);
        let rows = self.rows_mut(loc);
        if let Some(row) = rows.get_mut(i) {
            row.field = field;
            row.input = input;
            row.choice = match has_names {
                Some(true) => Some(0),
                _ => None,
            };
        }
        cx.notify();
    }

    /// Read one row into a rule, or `None` when the value is empty or invalid.
    fn collect_rule(&self, album_id: i64, row: &RowState, cx: &App) -> Option<VirtualRule> {
        let raw = match self.names_for(row.field) {
            Some(names) => row.choice.and_then(|i| names.get(i).cloned()).unwrap_or_default(),
            None => row.input.read(cx).value().to_string(),
        };
        let raw = raw.trim().to_string();
        if raw.is_empty() {
            return None;
        }
        let field = row.field;
        let (op, value) = match field {
            RuleField::Tag => (RuleOp::Has, raw.clone()),
            RuleField::DateFrom => (RuleOp::Gte, date_to_unix(&raw)?.to_string()),
            RuleField::DateTo => (RuleOp::Lte, date_to_unix(&raw)?.to_string()),
            RuleField::Filename => (RuleOp::Contains, raw.clone()),
            RuleField::Path => (RuleOp::Contains, raw.clone()),
            RuleField::Folder => (RuleOp::Eq, raw.parse::<i64>().ok()?.to_string()),
            RuleField::Person => (RuleOp::Has, raw.clone()),
            RuleField::Character => (RuleOp::Has, raw.clone()),
            RuleField::MediaType | RuleField::VideoCodec | RuleField::StashMatched
            | RuleField::StashFingerprint | RuleField::StashLookup
            | RuleField::FansMatched | RuleField::FansLookup => (RuleOp::Eq, raw),
            RuleField::Resolution => {
                let (w,h) = raw.split_once(['x','X','×'])?;
                let (w,h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
                if w == 0 || h == 0 { return None; }
                (RuleOp::Eq, format!("{w}x{h}"))
            }
            RuleField::DurationMin | RuleField::DurationMax => {
                let ms = seconds_to_ms(&raw)?;
                (if field == RuleField::DurationMin { RuleOp::Gte } else { RuleOp::Lte }, ms.to_string())
            }
        };
        Some(VirtualRule { id: 0, album_id, field, op, value })
    }

    /// Collect the mode, the rules, and the non-empty groups.
    fn collect(&self, album_id: i64, cx: &App) -> (RuleMatch, Vec<VirtualRule>, Vec<RuleGroup>) {
        let rules: Vec<VirtualRule> = self.rows.iter().filter_map(|r| self.collect_rule(album_id, r, cx)).collect();
        let mut groups = Vec::new();
        for g in &self.groups {
            let rules: Vec<VirtualRule> = g.rows.iter().filter_map(|r| self.collect_rule(album_id, r, cx)).collect();
            // Drop empty groups. The query builder also ignores them.
            if !rules.is_empty() {
                groups.push(RuleGroup { id: 0, rule_match: g.mode, rules });
            }
        }
        (self.mode, rules, groups)
    }

    fn mode_button(&self, id: String, mode: RuleMatch, short: bool, loc: Loc, cx: &mut Context<Self>) -> impl IntoElement {
        let ed = cx.entity();
        Button::new(SharedString::from(id)).label(mode_label(mode, short)).dropdown_menu(move |mut menu, _, _| {
            for m in [RuleMatch::Or, RuleMatch::And] {
                let ed = ed.clone();
                menu = menu.item(PopupMenuItem::new(mode_label(m, short)).on_click(move |_, _, cx| {
                    ed.update(cx, |this, cx| {
                        match loc {
                            None => this.mode = m,
                            Some(g) => this.groups[g].mode = m,
                        }
                        cx.notify();
                    });
                }));
            }
            menu
        })
    }

    fn render_row(&self, loc: Loc, i: usize, row: &RowState, cx: &mut Context<Self>) -> Div {
        let key = match loc {
            None => format!("r{i}"),
            Some(g) => format!("g{g}r{i}"),
        };
        let ed = cx.entity();
        let field_btn =
            Button::new(SharedString::from(format!("{key}-field"))).label(field_label(row.field)).dropdown_menu(
                move |mut menu, _, _| {
                    menu = menu.max_h(px(380.)).scrollable(true);
                    for (f, l) in FIELDS {
                        let ed = ed.clone();
                        let f = *f;
                        menu = menu.item(PopupMenuItem::new(*l).on_click(move |_, window, cx| {
                            ed.update(cx, |this, cx| this.set_field(loc, i, f, window, cx));
                        }));
                    }
                    menu
                },
            );
        let value: AnyElement = match self.names_for(row.field) {
            Some(names) => {
                let text = row.choice.and_then(|c| names.get(c).cloned()).unwrap_or_else(|| "(none known)".into());
                let names = names.clone();
                let ed = cx.entity();
                Button::new(SharedString::from(format!("{key}-pick")))
                    .label(text)
                    .dropdown_menu(move |mut menu, _, _| {
                        menu = menu.max_h(px(300.0)).scrollable(true);
                        for (ci, n) in names.iter().enumerate() {
                            let ed = ed.clone();
                            menu = menu.item(PopupMenuItem::new(n.clone()).on_click(move |_, _, cx| {
                                ed.update(cx, |this, cx| {
                                    if let Some(r) = this.rows_mut(loc).get_mut(i) {
                                        r.choice = Some(ci);
                                    }
                                    cx.notify();
                                });
                            }));
                        }
                        menu
                    })
                    .into_any_element()
            }
            None => Input::new(&row.input).into_any_element(),
        };
        let remove = Button::new(SharedString::from(format!("{key}-rm")))
            .label("✕")
            .on_click(cx.listener(move |this, _, _, cx| this.remove_row(loc, i, cx)));
        div().flex().flex_row().items_center().gap_2().child(field_btn).child(div().flex_1().child(value)).child(remove)
    }

    fn render_group(&self, g: usize, cx: &mut Context<Self>) -> Div {
        let state = &self.groups[g];
        let mut col = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(rgb(0x303036))
            .bg(rgb(0x202024));
        let remove = Button::new(SharedString::from(format!("g{g}-del")))
            .label("Remove group")
            .on_click(cx.listener(move |this, _, _, cx| {
                if g < this.groups.len() {
                    this.groups.remove(g);
                }
                cx.notify();
            }));
        col = col.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().text_sm().text_color(rgb(0xdddddd)).child("Group:"))
                .child(self.mode_button(format!("g{g}-mode"), state.mode, true, Some(g), cx))
                .child(remove),
        );
        for (i, row) in state.rows.iter().enumerate() {
            col = col.child(self.render_row(Some(g), i, row, cx));
        }
        col.child(
            div().flex().flex_row().child(
                Button::new(SharedString::from(format!("g{g}-add")))
                    .label("Add rule to group")
                    .on_click(cx.listener(move |this, _, window, cx| this.add_row(Some(g), window, cx))),
            ),
        )
    }
}

fn make_input(field: RuleField, text: &str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let ph = placeholder(field);
    let text = text.to_string();
    cx.new(|cx| {
        let mut st = InputState::new(window, cx).placeholder(ph);
        if !text.is_empty() {
            st.set_value(text, window, cx);
        }
        st
    })
}

impl Render for RulesEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().gap_2().pr_2();
        for (i, row) in self.rows.iter().enumerate() {
            list = list.child(self.render_row(None, i, row, cx));
        }
        for g in 0..self.groups.len() {
            list = list.child(self.render_group(g, cx));
        }
        let mut col = div()
            .flex()
            .flex_col()
            .gap_3()
            .py_2()
            .text_color(rgb(0xdddddd))
            .child(div().text_sm().child(format!("Rules for \"{}\"", self.album_name)))
            .child(div().flex().flex_row().child(self.mode_button("top-mode".into(), self.mode, false, None, cx)))
            .child(div().id("rules-scroll").max_h(px(380.0)).overflow_y_scroll().child(list))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        Button::new("add-rule")
                            .label("Add rule")
                            .on_click(cx.listener(|this, _, window, cx| this.add_row(None, window, cx))),
                    )
                    .child(
                        Button::new("add-group")
                            .label("Add group")
                            .on_click(cx.listener(|this, _, window, cx| this.add_group(window, cx))),
                    ),
            );
        if let Some(e) = &self.error {
            col = col.child(div().text_sm().text_color(rgb(0xe06060)).child(e.clone()));
        }
        col
    }
}

/// Open the rules editor for virtual album `album_id` as a dialog in `window`. `on_saved` runs after the rules are saved (the lead reloads the sidebar and the grid).
pub fn open_rules_editor(
    shared: Arc<crate::Shared>,
    album_id: i64,
    album_name: &str,
    on_saved: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let lib: Arc<Library> = shared.lib.clone();
    let name = album_name.to_string();
    let on_saved: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(on_saved);
    let task = cx.background_executor().spawn({
        let lib = lib.clone();
        async move {
            Loaded {
                rules: lib.virtual_album_rules(album_id).unwrap_or_default(),
                groups: lib.virtual_album_rule_groups(album_id).unwrap_or_default(),
                mode: lib
                    .virtual_albums()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|a| a.id == album_id)
                    .map(|a| a.rule_match)
                    .unwrap_or(RuleMatch::Or),
                persons: lib.persons().unwrap_or_default().into_iter().map(|(p, _)| p.name).collect(),
                characters: lib.characters().unwrap_or_default().into_iter().map(|(c, _)| c.name).collect(),
            }
        }
    });
    window
        .spawn(cx, async move |cx| {
            let data = task.await;
            let _ = cx.update(|window, cx| {
                let ed = cx.new(|cx| RulesEditor::new(data, &name, window, cx));
                window.open_dialog(cx, move |dialog, _, _| {
                    let save = {
                        let ed = ed.clone();
                        let lib = lib.clone();
                        let on_saved = on_saved.clone();
                        Button::new("save").primary().label("Save").on_click(move |_, window, cx| {
                            let editor = ed.read(cx);
                            let invalid = editor.rows.iter().chain(editor.groups.iter().flat_map(|g| &g.rows))
                                .any(|row| matches!(row.field, RuleField::DurationMin | RuleField::DurationMax | RuleField::Resolution | RuleField::VideoCodec)
                                     && editor.collect_rule(album_id, row, cx).is_none());
                            if invalid {
                                ed.update(cx, |this, cx| {
                                    this.error = Some("Check the video rules. Use seconds, a resolution such as 1920x1080, or a codec name.".into());
                                    cx.notify();
                                });
                                return;
                            }
                            let (mode, rules, groups) = editor.collect(album_id, cx);
                            match lib.set_virtual_album_rules_grouped(album_id, mode, &rules, &groups) {
                                Ok(_) => {
                                    window.close_dialog(cx);
                                    on_saved(window, cx);
                                }
                                Err(e) => {
                                    ed.update(cx, |this, cx| {
                                        this.error = Some(e.to_string());
                                        cx.notify();
                                    });
                                }
                            }
                        })
                    };
                    let cancel = Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx));
                    dialog
                        .title("Edit Rules")
                        .w(px(560.0))
                        .child(ed.clone())
                        .footer(div().flex().flex_row().justify_end().gap_2().child(cancel).child(save))
                });
            });
        })
        .detach();
}

/// The human-facing value for a rule (dates shown as YYYY-MM-DD).
fn display_value(rule: &VirtualRule) -> String {
    match rule.field {
        RuleField::DurationMin | RuleField::DurationMax => rule.value.parse::<u64>()
            .map(|ms| format!("{}.{:03}", ms / 1000, ms % 1000).trim_end_matches('0').trim_end_matches('.').to_string()).unwrap_or_default(),
        RuleField::DateFrom | RuleField::DateTo => {
            let ts: i64 = rule.value.parse().unwrap_or(0);
            unix_to_date(ts)
        }
        _ => rule.value.clone(),
    }
}

fn seconds_to_ms(raw: &str) -> Option<i64> {
    let (s, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let seconds = s.parse::<u64>().ok()?;
    let ms = format!("{fraction:0<3}").parse::<u64>().ok()?;
    seconds.checked_mul(1000)?.checked_add(ms)?.try_into().ok()
}

/// Parse a `YYYY-MM-DD` date into a Unix timestamp (UTC midnight). Returns
/// `None` when the format is wrong.
fn date_to_unix(s: &str) -> Option<i64> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    let y: i64 = parts[0].parse().ok()?;
    let m: i64 = parts[1].parse().ok()?;
    let d: i64 = parts[2].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86_400)
}

/// Format a Unix timestamp as `YYYY-MM-DD` (UTC).
fn unix_to_date(ts: i64) -> String {
    let (y, m, d) = civil_from_days(ts.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since the Unix epoch for a civil date. Howard Hinnant's algorithm.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil date (year, month, day) for a day count since the Unix epoch.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn video_seconds() {
        assert_eq!(seconds_to_ms("90.5"), Some(90500));
        assert_eq!(seconds_to_ms("0.001"), Some(1));
        assert_eq!(seconds_to_ms("120"), Some(120000));
        for raw in ["-1", "1.2324", "", "NaN", "999999999999999999"] {
            assert_eq!(seconds_to_ms(raw), None);
        }
    }

    #[::core::prelude::v1::test]
    fn date_roundtrip() {
        for s in ["1970-01-01", "2010-05-01", "2024-02-29", "1999-12-31"] {
            let ts = date_to_unix(s).unwrap();
            assert_eq!(unix_to_date(ts), s);
        }
        assert!(date_to_unix("not-a-date").is_none());
        assert!(date_to_unix("2020-13-01").is_none());
    }
}
