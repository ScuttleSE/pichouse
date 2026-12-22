//! Settings pane: Tag Database (PTR).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::prefs;
use pichouse::ptr;
use pichouse::ptr::place::{self, FsVerdict};

use crate::settings::{self as s, SettingsEvent};
use crate::Shared;

const DEFAULT_EXCLUDE: &str = "filename, title, source, url, page, booru";

pub struct PtrPane {
    shared: Arc<Shared>,
    enabled: bool,
    parents: bool,
    path: PathBuf,
    url: Entity<InputState>,
    key: Entity<InputState>,
    max_gb: Entity<InputState>,
    exclude: Entity<InputState>,
    status: String,
    fs_note: String,
    _subs: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for PtrPane {}

fn default_path() -> PathBuf {
    pichouse::db::shared_dir().unwrap_or_else(|_| PathBuf::from(".")).join("ptr.db")
}

fn current_path(shared: &Shared) -> PathBuf {
    let p = s::get_str(shared, prefs::KEY_PTR_PATH, "");
    if p.trim().is_empty() {
        default_path()
    } else {
        PathBuf::from(p)
    }
}

/// Civil date from days since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The status line and the filesystem note. This reads the disk.
fn read_status(path: &Path) -> (String, String) {
    let dir = path.parent().unwrap_or(Path::new("/"));
    let fs = match place::fs_info(dir) {
        Some((ty, free)) => {
            let extra = match place::check_fs(&ty) {
                FsVerdict::Ok => String::new(),
                FsVerdict::Warn(m) | FsVerdict::Refuse(m) => format!(" {m}"),
            };
            format!("Filesystem {ty}, {} GB free.{extra}", free / 1_000_000_000)
        }
        None => String::new(),
    };
    if !path.exists() {
        return ("No database at this location. Run ptr-sync for the first sync (see README).".into(), fs);
    }
    let size = place::db_size(path) as f64 / 1e9;
    let text = match ptr::lookup::PtrReader::open(path) {
        Ok(r) => match r.sync_state() {
            Some((idx, at)) => {
                let (y, m, d) = civil(at.div_euclid(86400));
                let secs = at.rem_euclid(86400);
                format!(
                    "{size:.1} GB. Last update index {idx}. Last sync {y}-{m:02}-{d:02} {:02}:{:02} UTC.",
                    secs / 3600,
                    secs % 3600 / 60
                )
            }
            None => format!("{size:.1} GB."),
        },
        Err(e) => format!("{size:.1} GB. Not ready: {e}"),
    };
    (text, fs)
}

impl PtrPane {
    pub fn new(shared: Arc<Shared>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (url, s1) = s::bound_input(&shared, prefs::KEY_PTR_URL, ptr::client::DEFAULT_BASE_URL, |t| Some(t.to_string()), None, window, cx);
        let (key, s2) = s::bound_input(&shared, prefs::KEY_PTR_KEY, "", |t| Some(t.to_string()), None, window, cx);
        key.update(cx, |st, cx| st.set_masked(true, window, cx));
        let (max_gb, s3) = s::bound_input(
            &shared,
            prefs::KEY_PTR_MAX_GB,
            "2",
            |t| t.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1000.0).to_string()),
            None,
            window,
            cx,
        );
        let (exclude, s4) = s::bound_input(&shared, prefs::KEY_PTR_EXCLUDE_NS, DEFAULT_EXCLUDE, |t| Some(t.to_string()), None, window, cx);
        let path = current_path(&shared);
        let mut pane = PtrPane {
            enabled: s::get_bool(&shared, prefs::KEY_PTR_ENABLED, false),
            parents: s::get_bool(&shared, prefs::KEY_PTR_PARENTS, false),
            path,
            url,
            key,
            max_gb,
            exclude,
            status: "Reading status…".into(),
            fs_note: String::new(),
            shared,
            _subs: vec![s1, s2, s3, s4],
        };
        pane.refresh_status(cx);
        pane
    }

    fn refresh_status(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let task = cx.background_executor().spawn(async move { read_status(&path) });
        cx.spawn(async move |this, cx| {
            let (status, fs) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.status = status;
                this.fs_note = fs;
                cx.notify();
            });
        })
        .detach();
    }

    fn set_path(&mut self, new: PathBuf, cx: &mut Context<Self>) {
        let old = self.path.clone();
        if new == old {
            return;
        }
        // Moving an existing database needs a job with progress.
        if old.exists() && !new.exists() {
            cx.emit(SettingsEvent::Status("Move PTR database: not yet ported to GPUI".into()));
            return;
        }
        let value = if new == default_path() { String::new() } else { new.to_string_lossy().to_string() };
        s::set_str(&self.shared, prefs::KEY_PTR_PATH, &value);
        self.path = new;
        self.status = "Reading status…".into();
        self.refresh_status(cx);
        cx.notify();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Folder for ptr.db".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(dir) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| this.set_path(dir.join("ptr.db"), cx));
                }
            }
        })
        .detach();
    }
}

impl Render for PtrPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        s::pane()
            .child(s::hint(
                "A local copy of the Hydrus Public Tag Repository (PTR). pichouse shows PTR tags for photos that are \
                 byte-identical to a file in the PTR. A re-saved or resized copy does not match. The database is \
                 large (about 75 GB). Put it on an SSD with enough free space.",
            ))
            .child(s::checkbox(
                "ptr-enabled",
                "Use the PTR tag database",
                self.enabled,
                cx.listener(|this, v: &bool, _, cx| {
                    this.enabled = *v;
                    s::set_bool(&this.shared, prefs::KEY_PTR_ENABLED, *v);
                    cx.notify();
                }),
            ))
            .child(s::section("Location"))
            .child(
                s::row("Location", div().text_sm().child(self.path.to_string_lossy().to_string()))
                    .child(s::button("ptr-change", "Change…", cx.listener(|this, _, _, cx| this.choose_folder(cx))))
                    .child(s::button("ptr-default", "Default", cx.listener(|this, _, _, cx| this.set_path(default_path(), cx)))),
            )
            .child(s::hint(self.fs_note.clone()))
            .child(s::row("Server", s::field(&self.url, 360.0)))
            .child(
                s::row("Access key", s::field(&self.key, 360.0)).child(s::button(
                    "ptr-key-help",
                    "Get the key",
                    |_, _, cx| cx.open_url(ptr::client::ACCESS_KEY_HELP_URL),
                )),
            )
            .child(
                s::row("Max GB per day", s::field(&self.max_gb, 80.0))
                    .child(s::hint("The PTR limits a client to about 2 GB per day. 0 means no limit.")),
            )
            .child(s::section("Lookup"))
            .child(s::row("Hide namespaces", s::field(&self.exclude, 360.0)))
            .child(s::hint("Comma-separated. Tags in these namespaces do not show and do not import."))
            .child(s::checkbox(
                "ptr-parents",
                "Add the parent tags (for example \"cat\" adds \"animal\")",
                self.parents,
                cx.listener(|this, v: &bool, _, cx| {
                    this.parents = *v;
                    s::set_bool(&this.shared, prefs::KEY_PTR_PARENTS, *v);
                    cx.notify();
                }),
            ))
            .child(s::section("Status"))
            .child(s::hint(self.status.clone()))
            .child(s::button(
                "ptr-refresh",
                "Refresh now",
                cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::Status("PTR refresh: not yet ported to GPUI".into()))),
            ))
    }
}
