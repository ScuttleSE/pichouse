//! AI tagging jobs: a folder, the whole library, or one photo. Worker threads
//! send `Msg` values through a channel. A task on the GPUI main thread reads
//! the channel and emits `AiTagEvent` values.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use pichouse::ai::{self, Client, GenOptions};
use pichouse::db::Library;
use pichouse::model::{AiStatus, Photo, TagSource};
use pichouse::{prefs, thumb};

use crate::Shared;

/// Send a refresh event after this many photos.
const REFRESH_EVERY: usize = 10;

pub enum AiTagEvent {
    /// Text for the main status bar.
    Status(String),
    /// Tags changed. Reload the grid tag state and the properties.
    Refresh,
    /// The job finished (also on error or cancel).
    Done,
}

enum Msg {
    Event(AiTagEvent),
    Finished,
}

pub struct AiTagger {
    shared: Arc<Shared>,
    tx: async_channel::Sender<Msg>,
    cancel: Arc<AtomicBool>,
    running: bool,
    manager: Arc<Mutex<ai::Manager>>,
    _reader: Task<()>,
}

impl EventEmitter<AiTagEvent> for AiTagger {}

impl AiTagger {
    pub fn new(shared: Arc<Shared>, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let reader = cx.spawn(async move |this, cx| {
            while let Ok(msg) = rx.recv().await {
                if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                    break;
                }
            }
        });
        AiTagger {
            shared,
            tx,
            cancel: Arc::new(AtomicBool::new(false)),
            running: false,
            manager: Arc::new(Mutex::new(ai::Manager::default())),
            _reader: reader,
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn cancel(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Event(ev) => cx.emit(ev),
            Msg::Finished => {
                self.running = false;
                cx.emit(AiTagEvent::Refresh);
                cx.emit(AiTagEvent::Done);
            }
        }
    }

    fn say(cx: &mut Context<Self>, m: &str) {
        cx.emit(AiTagEvent::Status(m.to_string()));
    }

    /// Load the config. Returns None and tells the user when AI is off.
    fn config(&self, cx: &mut Context<Self>) -> Option<ai::Config> {
        let cfg = prefs::load_ai_config(&self.shared.lib);
        if !cfg.enabled {
            Self::say(cx, "AI tagging is disabled. Enable it in Settings → AI Tagging.");
            return None;
        }
        Some(cfg)
    }

    /// Tag the untagged photos of one folder.
    pub fn tag_folder(&mut self, folder_id: i64, cx: &mut Context<Self>) {
        if folder_id == 0 {
            Self::say(cx, "Open a library folder first, or use \"Tag Library\".");
            return;
        }
        self.start(folder_id, cx);
    }

    /// Tag all untagged photos in the library.
    pub fn tag_library(&mut self, cx: &mut Context<Self>) {
        self.start(0, cx);
    }

    fn start(&mut self, folder_id: i64, cx: &mut Context<Self>) {
        let Some(cfg) = self.config(cx) else { return };
        if self.running {
            Self::say(cx, "AI tagging is already running.");
            return;
        }
        // Claim the job now, so a second call cannot start while the query runs.
        self.running = true;
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        Self::say(cx, "Contacting AI server…");
        let lib = self.shared.lib.clone();
        let query_lib = lib.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { query_lib.photos_needing_tags(folder_id, false) })
                .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(ids) if ids.is_empty() => {
                    this.running = false;
                    Self::say(cx, "No untagged photos found.");
                    cx.emit(AiTagEvent::Done);
                }
                Ok(ids) => this.run(ids, cfg, lib, cancel, cx),
                Err(e) => {
                    this.running = false;
                    Self::say(cx, &format!("AI tagging failed: {e}"));
                    cx.emit(AiTagEvent::Done);
                }
            });
        })
        .detach();
    }

    fn run(
        &mut self,
        ids: Vec<i64>,
        cfg: ai::Config,
        lib: Arc<Library>,
        cancel: Arc<AtomicBool>,
        _cx: &mut Context<Self>,
    ) {
        let tx = self.tx.clone();
        let manager = self.manager.clone();
        std::thread::spawn(move || {
            let client = Client::new(&cfg.host, cfg.port);
            if let Err(e) = manager.lock().unwrap().ensure_running(&cfg, &client) {
                send(&tx, AiTagEvent::Status(format!("AI tagging unavailable: {e}")));
                let _ = tx.send_blocking(Msg::Finished);
                return;
            }

            let total = ids.len();
            send(
                &tx,
                AiTagEvent::Status(format!("Loading model \"{}\"… (0/{total})", cfg.model)),
            );

            let client = Arc::new(client);
            let cfg = Arc::new(cfg);
            let done = Arc::new(Mutex::new((0usize, 0usize))); // (done, errors)
            let started = Arc::new(Mutex::new(0usize));
            let jobs: Arc<Mutex<VecDeque<i64>>> = Arc::new(Mutex::new(ids.into_iter().collect()));

            let workers = cfg.concurrency.max(1) as usize;
            let mut handles = Vec::new();
            for _ in 0..workers {
                let jobs = jobs.clone();
                let client = client.clone();
                let cfg = cfg.clone();
                let lib = lib.clone();
                let cancel = cancel.clone();
                let done = done.clone();
                let started = started.clone();
                let tx = tx.clone();
                handles.push(std::thread::spawn(move || loop {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let id = jobs.lock().unwrap().pop_front();
                    let Some(id) = id else { return };

                    {
                        let mut s = started.lock().unwrap();
                        *s += 1;
                        send(&tx, AiTagEvent::Status(format!("AI tagging {}/{total}…", *s)));
                    }

                    let ok = tag_one_photo(&lib, &client, &cfg, &cancel, id);

                    let (d, e) = {
                        let mut g = done.lock().unwrap();
                        g.0 += 1;
                        if !ok {
                            g.1 += 1;
                        }
                        (g.0, g.1)
                    };
                    if e > 0 {
                        send(
                            &tx,
                            AiTagEvent::Status(format!("AI tagging {d}/{total} ({e} failed)")),
                        );
                    } else {
                        send(&tx, AiTagEvent::Status(format!("AI tagging {d}/{total}")));
                    }
                    if d % REFRESH_EVERY == 0 {
                        send(&tx, AiTagEvent::Refresh);
                    }
                }));
            }
            for h in handles {
                let _ = h.join();
            }

            let (d, e) = *done.lock().unwrap();
            let final_msg = if cancel.load(Ordering::Relaxed) {
                format!("AI tagging stopped ({d}/{total} done)")
            } else if e > 0 {
                format!("AI tagging complete: {} tagged, {} failed", d - e, e)
            } else {
                format!("AI tagging complete: {d} tagged")
            };
            send(&tx, AiTagEvent::Status(final_msg));
            let _ = tx.send_blocking(Msg::Finished);
        });
    }

    /// Tag one photo in the background (the per-photo "Tag now").
    pub fn tag_photo(&mut self, photo: Photo, cx: &mut Context<Self>) {
        if photo.is_video { return; }
        let Some(cfg) = self.config(cx) else { return };
        Self::say(cx, &format!("Tagging {}…", photo.filename));
        let lib = self.shared.lib.clone();
        let manager = self.manager.clone();
        let tx = self.tx.clone();
        let never_cancel = Arc::new(AtomicBool::new(false));
        std::thread::spawn(move || {
            let client = Client::new(&cfg.host, cfg.port);
            if let Err(e) = manager.lock().unwrap().ensure_running(&cfg, &client) {
                send(&tx, AiTagEvent::Status(format!("AI tagging unavailable: {e}")));
                return;
            }
            tag_one_photo(&lib, &client, &cfg, &never_cancel, photo.id);
            send(&tx, AiTagEvent::Status(format!("Tagged {}", photo.filename)));
            send(&tx, AiTagEvent::Refresh);
        });
    }
}

fn send(tx: &async_channel::Sender<Msg>, ev: AiTagEvent) {
    let _ = tx.send_blocking(Msg::Event(ev));
}

/// Tag a single photo. Returns whether it succeeded.
fn tag_one_photo(
    lib: &Library,
    client: &Client,
    cfg: &ai::Config,
    cancel: &Arc<AtomicBool>,
    id: i64,
) -> bool {
    let p = match lib.photo_by_id(id) {
        Ok(Some(p)) => p,
        _ => return false,
    };
    let _ = lib.set_ai_status(id, AiStatus::Queued);
    if p.is_video { return false; }
    let img = match thumb::encode_for_ai(std::path::Path::new(&p.path), p.orientation, cfg.max_side)
    {
        Ok(b) => b,
        Err(_) => {
            let _ = lib.set_ai_status(id, AiStatus::Error);
            return false;
        }
    };
    let opts = GenOptions {
        num_thread: cfg.num_thread,
        num_ctx: cfg.num_ctx,
        num_predict: cfg.num_predict,
        keep_alive: cfg.keep_alive.clone(),
    };
    let res = match client.generate(&cfg.model, &cfg.prompt, &img, &opts) {
        Ok(r) => r,
        Err(_) => {
            if !cancel.load(Ordering::Relaxed) {
                let _ = lib.set_ai_status(id, AiStatus::Error);
            }
            return false;
        }
    };
    let tags = ai::parse_tags(&res.response, cfg.max_tags);
    if tags.is_empty() {
        let _ = lib.set_ai_status(id, AiStatus::Done);
        return true;
    }
    if lib.add_photo_tags(id, &tags, TagSource::Ai).is_err() {
        let _ = lib.set_ai_status(id, AiStatus::Error);
        return false;
    }
    let _ = lib.set_ai_status(id, AiStatus::Done);
    true
}
