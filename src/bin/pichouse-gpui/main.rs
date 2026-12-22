//! pichouse GPUI front end (work in progress on the `gpui` branch).

mod bg;
mod dnd;
mod grid;
mod grid_cell;
mod newfiles;
#[allow(dead_code)]
mod tagentry;
#[allow(dead_code)]
mod tagpopover;
mod gridmenu;
mod properties;
mod root;
mod shortcuts;
mod sidebar;
mod sidebar_albumtree;
mod sidebar_dialogs;
mod sidebar_nftree;
mod thumbs;
mod viewer;

use std::sync::Arc;

use gpui_kit::*;
use log::LevelFilter;
use pichouse::db::{self, Library};

pub struct Shared {
    pub lib: Arc<Library>,
    pub gen: Arc<pichouse::thumb::Generator>,
    pub prefs: pichouse::prefs::Prefs,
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
    let shared = Arc::new(Shared { lib, gen, prefs });

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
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
            "-h" | "--help" => {
                eprintln!("Usage: pichouse-gpui [-v|-vv|-vvv|-q] [--profile NAME]");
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
