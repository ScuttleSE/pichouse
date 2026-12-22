//! A tag input with autocomplete. The suggestion list sits under the input.
//! It shows the tags that start with the typed text, then the tags that
//! contain it. The most-used tags come first. A click on a suggestion adds
//! that tag. Enter adds the typed text. A comma splits the text into tags.

use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::db::Library;

const MAX_SUGGESTIONS: usize = 10;

pub enum TagEntryEvent {
    Submit(Vec<String>),
}

pub struct TagEntry {
    lib: Arc<Library>,
    pub input: Entity<InputState>,
    vocab: Arc<Vec<(String, i64)>>,
    hits: Vec<(String, i64)>,
    _sub: Subscription,
}

impl EventEmitter<TagEntryEvent> for TagEntry {}

impl TagEntry {
    pub fn new(lib: Arc<Library>, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.submit(window, cx),
            InputEvent::Change => this.update_hits(cx),
            _ => {}
        });
        let mut me = TagEntry { lib, input, vocab: Arc::new(Vec::new()), hits: Vec::new(), _sub: sub };
        me.reload_vocab(cx);
        me
    }

    /// Read the tag vocabulary again, in the background.
    pub fn reload_vocab(&mut self, cx: &mut Context<Self>) {
        let lib = self.lib.clone();
        let task = cx.background_executor().spawn(async move {
            let mut v: Vec<(String, i64)> = lib
                .all_tags()
                .unwrap_or_default()
                .into_iter()
                .map(|t| (t.name, t.count))
                .collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            v
        });
        cx.spawn(async move |this, cx| {
            let v = task.await;
            let _ = this.update(cx, |this, cx| {
                this.vocab = Arc::new(v);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.focus_handle(cx).focus(window, cx);
    }

    /// The text after the last comma, trimmed and in lower case.
    fn query(&self, cx: &App) -> String {
        let text = self.input.read(cx).value().to_string();
        text.rsplit(',').next().unwrap_or("").trim().to_lowercase()
    }

    fn update_hits(&mut self, cx: &mut Context<Self>) {
        let q = self.query(cx);
        self.hits.clear();
        if !q.is_empty() {
            let mut hits: Vec<&(String, i64)> =
                self.vocab.iter().filter(|(n, _)| n.to_lowercase().starts_with(&q)).collect();
            if hits.len() < MAX_SUGGESTIONS {
                hits.extend(self.vocab.iter().filter(|(n, _)| {
                    let l = n.to_lowercase();
                    !l.starts_with(&q) && l.contains(&q)
                }));
            }
            hits.retain(|(n, _)| n.to_lowercase() != q);
            hits.truncate(MAX_SUGGESTIONS);
            self.hits = hits.into_iter().cloned().collect();
        }
        cx.notify();
    }

    fn emit_names(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> =
            text.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        self.hits.clear();
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        if !names.is_empty() {
            cx.emit(TagEntryEvent::Submit(names));
            self.reload_vocab(cx);
        }
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        self.emit_names(&text, window, cx);
    }

    /// Replace the last comma segment with the suggestion and add all tags.
    fn accept(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        let head = match text.rfind(',') {
            Some(i) => &text[..=i],
            None => "",
        };
        let full = format!("{head}{name}");
        self.emit_names(&full, window, cx);
    }
}

impl Render for TagEntry {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col().rounded_md().bg(rgb(0x26262b)).border_1().border_color(rgb(0x303036));
        let show = !self.hits.is_empty();
        for (i, (name, count)) in self.hits.iter().enumerate() {
            let nm = name.clone();
            list = list.child(
                div()
                    .id(("sugg", i))
                    .px_2()
                    .py_1()
                    .text_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(0x2c2c33)))
                    .on_click(cx.listener(move |this, _, window, cx| this.accept(&nm, window, cx)))
                    .child(format!("{name}  ({count})")),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(Input::new(&self.input))
            .when(show, |d| d.child(list))
    }
}
