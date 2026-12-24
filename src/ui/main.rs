//! pichouse — a Picasa-like photo library GUI application for Linux (GPUI).

mod people;
mod aitag;
mod altpreview;
mod dedup;
mod bg;
mod charactersview;
#[allow(dead_code)]
mod facesview;
mod characters;
mod dnd;
#[allow(dead_code)]
mod editor;
mod export;
mod faceboxes;
mod facescan;
mod stylefacescan;
mod grid;
mod grid_sort;
mod immich;
mod immich_media;
mod grid_cell;
mod newfiles;
#[allow(dead_code)]
mod tagentry;
#[allow(dead_code)]
mod tagpopover;
#[allow(dead_code)]
mod groupsort;
mod gridmenu;
mod gridmenu_faces;
mod pathtip;
mod properties;
mod ptrjobs;
mod root;
#[allow(dead_code)]
mod settings;
mod settings_appearance;
mod settings_characters;
mod settings_faces;
mod settings_folders;
mod settings_immich;
mod settings_ptr;
mod settings_shortcuts;
mod settings_slideshow;
mod settings_storage;
mod settings_tagging;
mod settings_thumbs;
mod shortcuts;
mod smoothscroll;
mod sidebar;
mod sidebar_albumtree;
mod sidebar_dialogs;
mod sidebar_nftree;
mod stashjobs;
mod thumbs;
mod video_thumbs;
mod tagmanager;
mod viewer;
mod viewer_video;
mod vrules;
mod watcher;

use std::sync::Arc;

use gpui_kit::*;
use log::LevelFilter;
use pichouse::db::{self, Library};

pub struct Shared {
    videos: video_thumbs::Worker,
    pub lib: Arc<Library>,
    pub gen: Arc<pichouse::thumb::Generator>,
    prefs: std::sync::RwLock<pichouse::prefs::Prefs>,
}

impl Shared {
    pub fn prefs(&self) -> std::sync::RwLockReadGuard<'_, pichouse::prefs::Prefs> {
        self.prefs.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Read the prefs from the DB again after a settings change.
    pub fn reload_prefs(&self) {
        let p = pichouse::prefs::Prefs::load(&self.lib);
        *self.prefs.write().unwrap_or_else(|e| e.into_inner()) = p;
    }
}

fn main() {
    let level = match parse_args() {
        Ok(l) => l,
        Err(code) => std::process::exit(code),
    };
    env_logger::Builder::new()
        .filter_module("pichouse", level)
        .filter_module("pichouse_gpui", level)
        .init();

    let lib = match Library::open() {
        Ok(l) => Arc::new(l),
        Err(e) => {
            eprintln!("pichouse: cannot open the library: {e}");
            std::process::exit(1);
        }
    };
    let prefs = pichouse::prefs::Prefs::load(&lib);
    let gen = Arc::new(pichouse::thumb::Generator::new(prefs.active_size()));
    if prefs.save_all_sizes {
        gen.set_all_sizes(&prefs.sizes);
    }
    let videos = video_thumbs::Worker::new(lib.clone());
    let shared = Arc::new(Shared { lib, videos, gen, prefs: std::sync::RwLock::new(prefs) });

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_kit::component::Theme::change(gpui_kit::component::ThemeMode::Dark, None, cx);
            let bounds = Bounds::centered(None, size(px(1500.0), px(950.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("pichouse".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let shared = shared.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| root::Root::new(shared, window, cx))
            })
            .detach_and_log_err(cx);
        });
}

fn parse_args() -> Result<LevelFilter, i32> {
    let mut level = LevelFilter::Warn;
    let mut profile = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = if arg == "--profile" {
            Some(args.next().unwrap_or_default())
        } else {
            arg.strip_prefix("--profile=").map(str::to_string)
        };
        if let Some(name) = value {
            if !db::valid_profile_name(&name) {
                eprintln!("pichouse: bad profile name '{name}'");
                return Err(1);
            }
            profile = Some(name);
            continue;
        }
        match arg.as_str() {
            "--playback-licenses" => {
                println!("{}", pichouse_playback::LICENSES);
                return Err(0);
            }
            "-h" | "--help" => {
                eprintln!("Usage: pichouse [-v|-vv|-vvv|-q] [--profile NAME] [--playback-licenses]");
                return Err(0);
            }
            "-q" | "--quiet" => level = LevelFilter::Error,
            "-v" => level = LevelFilter::Info,
            "-vv" => level = LevelFilter::Debug,
            "-vvv" => level = LevelFilter::Trace,
            other => {
                eprintln!("pichouse: unknown argument '{other}'");
                return Err(1);
            }
        }
    }
    db::set_profile(profile);
    Ok(level)
}
