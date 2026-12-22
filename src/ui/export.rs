//! Export of "baked" copies: apply the non-destructive edits of each photo at
//! full resolution and write a new image file `<stem>-edited.<ext>`. The user
//! picks the format and the JPEG quality, then a destination folder.

use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::*;
use image::ImageEncoder;
use pichouse::model::{Photo, PhotoEdit};
use pichouse::prefs;

use crate::settings::{button, get_str, hint, set_str};
use crate::Shared;

#[derive(Clone)]
struct ExportOpts {
    png: bool,
    quality: u8,
}

fn load_opts(shared: &Shared) -> ExportOpts {
    let format = get_str(shared, prefs::KEY_EXPORT_FORMAT, prefs::DEFAULT_EXPORT_FORMAT);
    let quality = get_str(
        shared,
        prefs::KEY_EXPORT_JPEG_QUALITY,
        &prefs::DEFAULT_EXPORT_JPEG_QUALITY.to_string(),
    )
    .trim()
    .parse::<i32>()
    .unwrap_or(prefs::DEFAULT_EXPORT_JPEG_QUALITY)
    .clamp(1, 100) as u8;
    ExportOpts { png: format == "png", quality }
}

/// Show the options dialog, then the folder picker, then export.
pub fn export_photos(
    shared: Arc<Shared>,
    photos: Vec<Photo>,
    window: &mut Window,
    cx: &mut App,
) {
    let photos: Vec<Photo> = photos.into_iter().filter(|p| p.id != 0 && !p.is_video).collect();
    if photos.is_empty() {
        return;
    }
    let opts = load_opts(&shared);
    let png = Rc::new(Cell::new(opts.png));
    let quality = cx.new(|cx| {
        InputState::new(window, cx).default_value(opts.quality.to_string())
    });
    let count = photos.len();
    let handle = window.window_handle();

    let go = {
        let shared = shared.clone();
        let png = png.clone();
        let quality = quality.clone();
        let photos = photos.clone();
        Rc::new(move |window: &mut Window, cx: &mut App| {
            let q = quality
                .read(cx)
                .value()
                .trim()
                .parse::<i32>()
                .unwrap_or(prefs::DEFAULT_EXPORT_JPEG_QUALITY)
                .clamp(1, 100) as u8;
            let opts = ExportOpts { png: png.get(), quality: q };
            set_str(&shared, prefs::KEY_EXPORT_FORMAT, if opts.png { "png" } else { "jpeg" });
            set_str(&shared, prefs::KEY_EXPORT_JPEG_QUALITY, &q.to_string());
            window.close_dialog(cx);
            choose_and_export(shared.clone(), photos.clone(), opts, handle, cx);
        })
    };

    window.open_dialog(cx, move |dialog, _, _| {
        let is_png = png.get();
        let fmt_button = |id: &'static str, label: &'static str, want_png: bool| {
            let png = png.clone();
            let on = is_png == want_png;
            button(id, label, move |_, window, _| {
                png.set(want_png);
                window.refresh();
            })
            .when(on, |d| d.bg(rgb(0x2f4f7f)))
        };
        let go = go.clone();
        dialog
            .title("Export edited copies")
            .w(px(380.0))
            .child(
                div()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(div().text_sm().child(format!("Export {count} photo(s) with edits baked in.")))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(div().w(px(100.0)).text_sm().child("Format"))
                            .child(fmt_button("fmt-jpeg", "JPEG", false))
                            .child(fmt_button("fmt-png", "PNG", true)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .when(is_png, |d| d.opacity(0.4))
                            .child(div().w(px(100.0)).text_sm().child("JPEG quality"))
                            .child(div().w(px(80.0)).child(Input::new(&quality))),
                    )
                    .child(hint("Quality 1 to 100. It applies to JPEG only.")),
            )
            .footer(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(
                        Button::new("ok")
                            .primary()
                            .label("Choose destination…")
                            .on_click(move |_, window, cx| go(window, cx)),
                    ),
            )
    });
}

fn choose_and_export(
    shared: Arc<Shared>,
    photos: Vec<Photo>,
    opts: ExportOpts,
    handle: AnyWindowHandle,
    cx: &mut App,
) {
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Export".into()),
    });
    let bg = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = rx.await else {
            return;
        };
        let Some(dir) = paths.into_iter().next() else {
            return;
        };
        let dir2 = dir.clone();
        let (ok, errors) = bg.spawn(async move { run_export(&shared, &photos, &dir2, &opts) }).await;
        let note = if errors.is_empty() {
            Notification::success(format!("Exported {ok} photos to {}", dir.display()))
        } else {
            let shown: Vec<&str> = errors.iter().take(3).map(|s| s.as_str()).collect();
            Notification::error(format!(
                "Exported {ok} photos to {}. {} failed: {}",
                dir.display(),
                errors.len(),
                shown.join("; ")
            ))
        };
        let _ = handle.update(cx, |_, window, cx| window.push_notification(note, cx));
    })
    .detach();
}

/// Bake and write every photo. Return the success count and the error texts.
fn run_export(
    shared: &Shared,
    photos: &[Photo],
    dir: &Path,
    opts: &ExportOpts,
) -> (usize, Vec<String>) {
    let ids: Vec<i64> = photos.iter().map(|p| p.id).collect();
    let edits = match shared.lib.photo_edits_for_photos(&ids) {
        Ok(edits) => edits,
        Err(e) => return (0, vec![format!("Could not read the saved edits: {e}")]),
    };
    let ext = if opts.png { "png" } else { "jpg" };
    let mut ok = 0;
    let mut errors = Vec::new();
    for photo in photos {
        let edit = edits.get(&photo.id).cloned().unwrap_or_else(|| PhotoEdit {
            photo_id: photo.id,
            ..Default::default()
        });
        match bake_and_write(shared, photo, &edit, dir, ext, opts) {
            Ok(()) => ok += 1,
            Err(e) => errors.push(e),
        }
    }
    (ok, errors)
}

fn bake_and_write(
    shared: &Shared,
    photo: &Photo,
    edit: &PhotoEdit,
    dir: &Path,
    ext: &str,
    opts: &ExportOpts,
) -> Result<(), String> {
    let img = load_image(shared, photo)
        .ok_or_else(|| format!("Could not read the source image for {}", photo.filename))?;
    let img = rotate_full(img, photo.orientation);
    let out = pichouse::edit::apply_edits(img, edit);
    write_new(&out, dir, &stem(&photo.filename), ext, opts).map(|_| ())
}

/// Load the original: a local file or an Immich asset.
fn load_image(shared: &Shared, photo: &Photo) -> Option<image::RgbaImage> {
    if let Some(rest) = photo.path.strip_prefix("immich://") {
        let (sid, asset) = rest.split_once('/')?;
        let sid: i64 = sid.parse().ok()?;
        if asset.is_empty() {
            return None;
        }
        let server = shared.lib.immich_server(sid).ok()??;
        let client = pichouse::immich::Client::new(&server.base_url, &server.api_key);
        let bytes = client.asset_original(asset).ok()?;
        return Some(image::load_from_memory(&bytes).ok()?.to_rgba8());
    }
    let img = image::ImageReader::open(&photo.path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    Some(img.to_rgba8())
}

/// Write `img` to the first free name `<stem>-edited[-n].<ext>` in `dir`.
/// Never replace a file. Remove the new file when the write fails.
fn write_new(
    img: &image::RgbaImage,
    dir: &Path,
    stem: &str,
    ext: &str,
    opts: &ExportOpts,
) -> Result<PathBuf, String> {
    let mut path = dir.join(format!("{stem}-edited.{ext}"));
    let mut n = 2;
    let file = loop {
        match std::fs::File::create_new(&path) {
            Ok(f) => break f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                path = dir.join(format!("{stem}-edited-{n}.{ext}"));
                n += 1;
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    };
    if let Err(e) = write_image(img, file, opts) {
        let _ = std::fs::remove_file(&path);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(path)
}

fn write_image(img: &image::RgbaImage, file: std::fs::File, opts: &ExportOpts) -> Result<(), String> {
    let mut w = std::io::BufWriter::new(file);
    if opts.png {
        img.write_to(&mut w, image::ImageFormat::Png).map_err(|e| e.to_string())?;
    } else {
        let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, opts.quality)
            .write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
            .map_err(|e| e.to_string())?;
    }
    w.flush().map_err(|e| e.to_string())
}

/// Rotate a full-resolution image clockwise by 0/90/180/270 degrees.
fn rotate_full(img: image::RgbaImage, degrees: i32) -> image::RgbaImage {
    match ((degrees % 360) + 360) % 360 {
        90 => image::imageops::rotate90(&img),
        180 => image::imageops::rotate180(&img),
        270 => image::imageops::rotate270(&img),
        _ => img,
    }
}

fn stem(filename: &str) -> String {
    match filename.rsplit_once('.') {
        Some((s, _)) => s.to_string(),
        None => filename.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{run_export, write_new, ExportOpts};
    use crate::Shared;
    use pichouse::db::Library;
    use pichouse::model::Photo;
    use std::sync::Arc;

    #[test]
    fn export_keeps_existing_files() {
        let dir = std::env::temp_dir().join(format!("pichouse-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img = image::RgbaImage::from_pixel(5, 3, image::Rgba([1, 2, 3, 255]));
        for (png, ext) in [(false, "jpg"), (true, "png")] {
            let first = dir.join(format!("a-edited.{ext}"));
            let second = dir.join(format!("a-edited-2.{ext}"));
            std::fs::write(&first, b"one").unwrap();
            std::fs::write(&second, b"two").unwrap();
            let out = write_new(&img, &dir, "a", ext, &ExportOpts { png, quality: 90 }).unwrap();
            assert_eq!(out, dir.join(format!("a-edited-3.{ext}")));
            assert_eq!(std::fs::read(&first).unwrap(), b"one");
            assert_eq!(std::fs::read(&second).unwrap(), b"two");
            assert_eq!(image::image_dimensions(&out).unwrap(), (5, 3));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_writes_nothing_when_edits_cannot_be_read() {
        let dir = std::env::temp_dir().join(format!("pichouse-exportfail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        let source = dir.join("a.png");
        image::RgbaImage::new(2, 2).save(&source).unwrap();
        let db = dir.join("library.db");
        let lib = Arc::new(Library::open_at(&db).unwrap());
        rusqlite::Connection::open(&db)
            .unwrap()
            .execute_batch("DROP TABLE photo_edits")
            .unwrap();
        let prefs = pichouse::prefs::Prefs::load(&lib);
        let gen = Arc::new(pichouse::thumb::Generator::new(0));
        let videos = crate::video_thumbs::Worker::new(lib.clone());
        let shared = Shared { lib, videos, gen, prefs: std::sync::RwLock::new(prefs) };
        let photo = Photo {
            id: 1,
            path: source.to_string_lossy().into_owned(),
            filename: "a.png".into(),
            ..Default::default()
        };

        let opts = ExportOpts { png: true, quality: 90 };
        let (ok, errors) = run_export(&shared, &[photo], &out, &opts);
        assert_eq!((ok, errors.len()), (0, 1));
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
