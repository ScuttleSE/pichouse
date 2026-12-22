//! Settings pane: Tagging (General and AI tabs).

use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

const ICON_MODES: [(&str, &str); 4] = [
    ("auto", "Tagged photos always, untagged on mouseover"),
    ("hover", "Only on mouseover"),
    ("always", "Always"),
    ("off", "Off"),
];

const ICON_SHAPES: [(&str, &str); 3] = [("tag", "Tag"), ("dot", "Dot"), ("hash", "Hash sign (#)")];

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    General,
    Ai,
}

pub struct TaggingPane {
    shared: Arc<Shared>,
    tab: Tab,
    mode: String,
    shape: String,
    enabled: bool,
    manage: bool,
    host: Entity<InputState>,
    port: Entity<InputState>,
    model: Entity<InputState>,
    concurrency: Entity<InputState>,
    threads: Entity<InputState>,
    ctx: Entity<InputState>,
    predict: Entity<InputState>,
    binary: Entity<InputState>,
    test_msg: String,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for TaggingPane {}

impl TaggingPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = prefs::load_ai_config(&shared.lib);
        let mut subs = Vec::new();
        let mut inp = |key: &'static str,
                       default: String,
                       check: Box<dyn Fn(&str) -> Option<String>>,
                       window: &mut Window,
                       cx: &mut Context<Self>| {
            let (i, sub) = s::bound_input(&shared, key, &default, check, None, window, cx);
            subs.push(sub);
            i
        };
        let host = inp(
            prefs::KEY_AI_HOST,
            cfg.host.clone(),
            Box::new(|t| Some(t.trim().to_string())),
            window,
            cx,
        );
        let port = inp(
            prefs::KEY_AI_PORT,
            cfg.port.to_string(),
            Box::new(|t| t.trim().parse::<u16>().ok().filter(|n| *n > 0).map(|n| n.to_string())),
            window,
            cx,
        );
        let model = inp(
            prefs::KEY_AI_MODEL,
            cfg.model.clone(),
            Box::new(|t| Some(t.trim().to_string())),
            window,
            cx,
        );
        let concurrency = inp(
            prefs::KEY_AI_CONCURRENCY,
            cfg.concurrency.to_string(),
            Box::new(s::int_range(1, 16)),
            window,
            cx,
        );
        let threads = inp(
            prefs::KEY_AI_NUM_THREAD,
            cfg.num_thread.to_string(),
            Box::new(s::int_range(0, 128)),
            window,
            cx,
        );
        let ctx = inp(
            prefs::KEY_AI_NUM_CTX,
            cfg.num_ctx.to_string(),
            Box::new(s::int_range(0, 32768)),
            window,
            cx,
        );
        let predict = inp(
            prefs::KEY_AI_NUM_PREDICT,
            cfg.num_predict.to_string(),
            Box::new(s::int_range(16, 4096)),
            window,
            cx,
        );
        let binary = inp(
            prefs::KEY_AI_BINARY,
            cfg.binary_path.clone(),
            Box::new(|t| Some(t.trim().to_string())),
            window,
            cx,
        );
        TaggingPane {
            tab: Tab::General,
            mode: s::get_str(&shared, prefs::KEY_TAG_ICON_MODE, "auto"),
            shape: s::get_str(&shared, prefs::KEY_TAG_ICON_SHAPE, "tag"),
            enabled: cfg.enabled,
            manage: cfg.manage,
            host,
            port,
            model,
            concurrency,
            threads,
            ctx,
            predict,
            binary,
            test_msg: String::new(),
            shared,
            _subs: subs,
        }
    }

    fn choice(
        &self,
        id: &'static str,
        choices: &'static [(&'static str, &'static str)],
        current: &str,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut d = div().flex().flex_col().gap_1();
        for (i, (val, label)) in choices.iter().enumerate() {
            let on = *val == current;
            let val = *val;
            d = d.child(
                div()
                    .id((id, i))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!on, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        s::set_str(&this.shared, key, val);
                        if key == prefs::KEY_TAG_ICON_MODE {
                            this.mode = val.to_string();
                        } else {
                            this.shape = val.to_string();
                        }
                        cx.emit(SettingsEvent::GridChanged);
                        cx.notify();
                    }))
                    .child(*label),
            );
        }
        d
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        let cfg = prefs::load_ai_config(&self.shared.lib);
        self.test_msg = "Checking…".into();
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let client = pichouse::ai::Client::new(&cfg.host, cfg.port);
            match client.detect() {
                Ok((true, models)) => {
                    let present = models
                        .iter()
                        .any(|m| m == &cfg.model || m.starts_with(&format!("{}:", cfg.model)));
                    if present {
                        format!("Server OK. Model \"{}\" is installed.", cfg.model)
                    } else {
                        format!(
                            "Server OK, but model \"{}\" is not installed. Run: ollama pull {}",
                            cfg.model, cfg.model
                        )
                    }
                }
                _ => format!(
                    "No Ollama server found at {}:{}. Start Ollama or enable managed mode.",
                    cfg.host, cfg.port
                ),
            }
        });
        cx.spawn(async move |this, cx| {
            let msg = task.await;
            this.update(cx, |this, cx| {
                this.test_msg = msg;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn general(&self, cx: &mut Context<Self>) -> Div {
        s::pane()
            .child(s::section("Tag icon on thumbnails"))
            .child(s::row("Show the icon", self.choice("mode", &ICON_MODES, &self.mode, prefs::KEY_TAG_ICON_MODE, cx)))
            .child(s::row("Icon shape", self.choice("shape", &ICON_SHAPES, &self.shape, prefs::KEY_TAG_ICON_SHAPE, cx)))
    }

    fn ai(&self, cx: &mut Context<Self>) -> Div {
        s::pane()
            .child(s::hint(
                "Tag photos with a local Ollama vision model. Nothing leaves your machine.",
            ))
            .child(s::checkbox(
                "ai-enabled",
                "Enable AI tagging",
                self.enabled,
                cx.listener(|this, v: &bool, _, cx| {
                    this.enabled = *v;
                    s::set_bool(&this.shared, prefs::KEY_AI_ENABLED, *v);
                    cx.notify();
                }),
            ))
            .child(s::row("Host", s::field(&self.host, 240.0)))
            .child(s::row("Port", s::field(&self.port, 80.0)))
            .child(s::row("Model", s::field(&self.model, 240.0)))
            .child(s::row("Concurrency", s::field(&self.concurrency, 80.0)))
            .child(s::row("CPU threads", s::field(&self.threads, 80.0)))
            .child(s::row("Context size", s::field(&self.ctx, 80.0)))
            .child(s::row("Max tokens", s::field(&self.predict, 80.0)))
            .child(s::section("Ollama"))
            .child(s::checkbox(
                "ai-manage",
                "Let pichouse start Ollama automatically when needed",
                self.manage,
                cx.listener(|this, v: &bool, _, cx| {
                    this.manage = *v;
                    s::set_bool(&this.shared, prefs::KEY_AI_MANAGE, *v);
                    cx.notify();
                }),
            ))
            .child(s::row("ollama path", s::field(&self.binary, 320.0)))
            .child(s::hint("Leave the path empty to search PATH."))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(s::button(
                        "ai-test",
                        "Test Connection",
                        cx.listener(|this, _, _, cx| this.test_connection(cx)),
                    ))
                    .child(div().text_sm().child(self.test_msg.clone())),
            )
    }
}

impl Render for TaggingPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = div().flex().flex_row().gap_1();
        for (i, (tab, label)) in [(Tab::General, "General"), (Tab::Ai, "AI")].into_iter().enumerate() {
            let on = self.tab == tab;
            tabs = tabs.child(
                div()
                    .id(("tag-tab", i))
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(0x2f4f7f)))
                    .when(!on, |d| d.hover(|d| d.bg(rgb(0x2c2c33))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        let body = match self.tab {
            Tab::General => self.general(cx),
            Tab::Ai => self.ai(cx),
        };
        s::pane().child(tabs).child(body)
    }
}
