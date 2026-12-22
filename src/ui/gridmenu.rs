//! The grid context menu and its actions.

use std::cell::Cell;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::model::Photo;

use crate::grid::{Grid, GridEvent, Source};

/// Build the menu for the current selection.
pub fn build(grid: WeakEntity<Grid>, menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let Some(g) = grid.upgrade() else { return menu };
    let (photos, source, valbums) = {
        let g = g.read(cx);
        let mut va = g.shared.lib.virtual_albums().unwrap_or_default();
        va.sort_by_key(|v| v.name.to_lowercase());
        (g.selected_photos(), g.source.clone(), va)
    };
    if photos.is_empty() {
        return menu.item(PopupMenuItem::new("No photo selected").disabled(true));
    }
    if photos.iter().any(|p| p.id <= 0) {
        return menu.item(PopupMenuItem::new("Immich photo: no local actions").disabled(true));
    }
    let n = photos.len();
    let ids: Vec<i64> = photos.iter().map(|p| p.id).collect();
    let mut menu = menu;

    if n == 1 && !photos[0].is_video {
        let p = photos[0].clone();
        let gw = grid.clone();
        menu = menu.item(PopupMenuItem::new("Copy image").on_click(move |_, _, cx| {
            log::debug!("menu: copy image");
            if let Some(g) = gw.upgrade() {
                g.update(cx, |g, cx| copy_image(g, p.clone(), false, cx));
            }
        }));
        let p = photos[0].clone();
        let gw = grid.clone();
        menu = menu.item(PopupMenuItem::new("Copy small image").on_click(move |_, _, cx| {
            log::debug!("menu: copy small image");
            if let Some(g) = gw.upgrade() {
                g.update(cx, |g, cx| copy_image(g, p.clone(), true, cx));
            }
        }));
    }
    if n == 1 {
        let folder_id = photos[0].folder_id;
        let gw = grid.clone();
        menu = menu.item(PopupMenuItem::new("Show source folder").on_click(move |_, _, cx| {
            log::debug!("menu: show source folder {folder_id}");
            if let Some(g) = gw.upgrade() {
                g.update(cx, |_, cx| cx.emit(GridEvent::ShowFolder(folder_id)));
            }
        }));
    }
    let images: Vec<_> = photos.iter().filter(|p| !p.is_video).collect();
    if !images.is_empty() {
        let gw = grid.clone();
        let ids: Vec<_> = images.iter().map(|p| p.id).collect();
        let n = images.len();
        let label = if n == 1 { "Rotate 90°".to_string() } else { format!("Rotate {n} photos 90°") };
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
            if let Some(g) = gw.upgrade() {
                g.update(cx, |g, cx| g.rotate(&ids, window, cx));
            }
        }));
    }
    if !images.is_empty() {
        let shared = g.read(cx).shared.clone();
        let n = images.len();
        let photos: Vec<_> = images.iter().copied().cloned().collect();
        let label = if n == 1 { "Export…".to_string() } else { format!("Export {n} photos…") };
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
            crate::export::export_photos(shared.clone(), photos.clone(), window, cx);
        }));
    }

    if !images.is_empty() {
        let shared = g.read(cx).shared.clone();
        let ids: Vec<_> = images.iter().map(|p| p.id).collect();
        menu = crate::gridmenu_faces::append(&grid, shared.clone(), ids.clone(), source.clone(), menu);
        if crate::ptrjobs::available(&shared.lib) {
            let gw = grid.clone();
            let ids = ids.clone();
            menu = menu.separator().item(PopupMenuItem::new("Add PTR tags").on_click(move |_, _, cx| {
                let Some(g) = gw.upgrade() else { return };
                g.update(cx, |g, cx| {
                    let msg = match crate::ptrjobs::import(&g.shared.lib, &ids) {
                        Ok(n) => format!("Added {n} PTR tags."),
                        Err(e) => format!("PTR import failed: {e}"),
                    };
                    g.refresh_tag_state(cx);
                    cx.emit(GridEvent::TagsChanged);
                    cx.emit(GridEvent::Status(msg));
                });
            }));
        }
    }

    menu = menu.separator();
    {
        let gw = grid.clone();
        let ids = ids.clone();
        menu = menu.submenu("Add to Virtual Album", window, cx, move |mut sub, _, _| {
            if valbums.is_empty() {
                return sub.item(PopupMenuItem::new("No virtual albums").disabled(true));
            }
            for v in &valbums {
                let gw = gw.clone();
                let ids = ids.clone();
                let vid = v.id;
                sub = sub.item(PopupMenuItem::new(v.name.clone()).on_click(move |_, _, cx| {
                    log::debug!("menu: add {} photos to virtual album {vid}", ids.len());
                    if let Some(g) = gw.upgrade() {
                        g.update(cx, |g, cx| {
                            let _ = g.shared.lib.add_photos_to_virtual_album(vid, &ids);
                            cx.emit(GridEvent::LibraryChanged);
                        });
                    }
                }));
            }
            sub
        });
    }
    {
        let gw = grid.clone();
        let ids = ids.clone();
        menu = menu.item(PopupMenuItem::new("New Virtual Album from selection…").on_click(move |_, window, cx| {
            new_virtual_album_dialog(gw.clone(), ids.clone(), window, cx);
        }));
    }
    if let Some(Source::VirtualAlbum(vid)) = source {
        let gw = grid.clone();
        menu = menu.item(PopupMenuItem::new("Remove from this album").on_click(move |_, _, cx| {
            if let Some(g) = gw.upgrade() {
                g.update(cx, |g, cx| {
                    let _ = g.shared.lib.remove_photos_from_virtual_album(vid, &ids);
                    g.reload(cx);
                    cx.emit(GridEvent::LibraryChanged);
                });
            }
        }));
    }
    menu
}

fn new_virtual_album_dialog(grid: WeakEntity<Grid>, ids: Vec<i64>, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("Album name"));
    let handle = window.window_handle();
    {
        let grid = grid.clone();
        let ids = ids.clone();
        cx.subscribe(&input, move |input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let name = input.read(cx).value().trim().to_string();
                if create_virtual_album(&grid, &ids, &name, cx) {
                    let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
                }
            }
        })
        .detach();
    }
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            input.focus_handle(cx).focus(window, cx);
        }
        let create = {
            let input = input.clone();
            let grid = grid.clone();
            let ids = ids.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                if create_virtual_album(&grid, &ids, &name, cx) {
                    window.close_dialog(cx);
                }
            }
        };
        dialog
            .title("New Virtual Album")
            .w(px(420.0))
            .child(div().py_2().child(Input::new(&input)))
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("create").primary().label("Create").on_click(create)),
            )
    });
}

/// Create a virtual album with the photos. Returns false for an empty name.
fn create_virtual_album(grid: &WeakEntity<Grid>, ids: &[i64], name: &str, cx: &mut App) -> bool {
    if name.is_empty() {
        return false;
    }
    if let Some(g) = grid.upgrade() {
        g.update(cx, |g, cx| {
            match g.shared.lib.create_virtual_album(name, 0) {
                Ok(vid) => {
                    log::debug!("menu: created virtual album {vid}");
                    let _ = g.shared.lib.add_photos_to_virtual_album(vid, ids);
                }
                Err(e) => log::warn!("create virtual album failed: {e}"),
            }
            cx.emit(GridEvent::LibraryChanged);
        });
    }
    true
}

/// Copy a photo to the clipboard. `small` limits the long side to the
/// `clip.small_side` setting. The `clip.jpeg` setting selects the format.
fn copy_image(g: &mut Grid, p: Photo, small: bool, cx: &mut Context<Grid>) {
    let edit = g.edit_of(p.id);
    let lib = &g.shared.lib;
    let side: u32 = if small {
        lib.get_setting(pichouse::prefs::KEY_CLIP_SMALL_SIDE, "1280").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1280)
    } else {
        0
    };
    let jpeg = lib.get_setting(pichouse::prefs::KEY_CLIP_JPEG, "0").ok().as_deref() == Some("1");
    let work = cx.background_executor().spawn(async move {
        let img = pichouse::thumb::decode_for_view(std::path::Path::new(&p.path), p.orientation, &edit, side).ok()?;
        let mut bytes = Vec::new();
        let img = image::DynamicImage::ImageRgba8(img);
        let mut out = std::io::Cursor::new(&mut bytes);
        if jpeg {
            let rgb = img.into_rgb8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&rgb).ok()?;
        } else {
            img.write_to(&mut out, image::ImageFormat::Png).ok()?;
        }
        Some(copy_bytes(&bytes, if jpeg { "image/jpeg" } else { "image/png" }))
    });
    cx.emit(GridEvent::Status("Copying image to clipboard…".into()));
    cx.spawn(async move |this, cx| {
        let png = work.await;
        let _ = this.update(cx, |_, cx| {
            let msg = match png {
                Some(Ok(())) => "Image copied to clipboard.".to_string(),
                Some(Err(e)) => format!("Could not copy the image: {e}"),
                None => "Could not read the image.".to_string(),
            };
            cx.emit(GridEvent::Status(msg));
        });
    })
    .detach();
}

/// Put an image on the system clipboard. The GPUI Linux clipboard sends text
/// only, so this uses wl-copy on Wayland and xclip on X11.
fn copy_bytes(png: &[u8], mime: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let (prog, args): (&str, &[&str]) = if wayland {
        ("wl-copy", &["--type", mime])
    } else {
        ("xclip", &["-selection", "clipboard", "-t", mime, "-i"])
    };
    log::debug!("clipboard: {prog} with {} bytes", png.len());
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run {prog} ({e}). Install {}.", if wayland { "wl-clipboard" } else { "xclip" }))?;
    child
        .stdin
        .take()
        .ok_or("no stdin")?
        .write_all(png)
        .map_err(|e| e.to_string())?;
    // wl-copy forks and keeps serving the clipboard. The parent exits soon.
    let _ = child.wait();
    Ok(())
}
