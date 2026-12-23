//! Compare one local video with one pending StashDB scene.

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::{db::PendingMatch, prefs::KEY_STASHDB_API_KEY, stashbox::client::Client};
use pichouse::stashbox::{backfill, durations_match};

use super::Root;
use crate::{Shared, grid_cell::duration_label, properties::human_size, thumbs::to_render_image};

type Preview = Arc<RenderImage>;

struct Review {
    shared: Arc<Shared>,
    root: WeakEntity<Root>,
    items: Vec<PendingMatch>,
    index: usize,
    stop: Arc<AtomicBool>,
    poster: Option<Preview>,
    poster_label: &'static str,
    cover: Option<Preview>,
    cover_label: &'static str,
    duration: Option<i64>,
    fingerprint_ms: Option<i64>,
    verified: bool,
    loading: bool,
    error: Option<String>,
}

impl Root {
    pub(super) fn open_stash_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let work = cx.background_executor().spawn(async move { lib.unconfirmed_stashdb_api_matches() });
        cx.spawn_in(window, async move |root, cx| {
            let result = work.await;
            let _ = root.update_in(cx, |r, window, cx| {
                let items = match result {
                    Ok(items) => items,
                    Err(e) => {
                        r.set_message(format!("Cannot read Stash matches: {e}"), cx);
                        return;
                    }
                };
                let owner = cx.entity().downgrade();
                let view = cx.new(|cx: &mut Context<Review>| {
                    cx.on_release(|this, cx| this.clear_images(cx)).detach();
                    Review {
                        shared: r.shared.clone(), root: owner, items, index: 0,
                        stop: Arc::new(AtomicBool::new(false)), poster: None, poster_label: "",
                        cover: None, cover_label: "", duration: None, fingerprint_ms: None,
                        verified: false, loading: false, error: None,
                    }
                });
                view.update(cx, |review, cx| review.show(0, window, cx));
                window.open_dialog(cx, move |dialog, window, cx| {
                    let review = view.read(cx);
                    let mut footer = div().w_full().min_w_0().flex().flex_wrap().gap_2().items_center();
                    let close = Button::new("review-close").label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx));
                    let dialog = dialog.centered().w(px(1000.0));
                    let Some(item) = review.items.get(review.index) else {
                        return dialog.title("Review Stash Matches").child("No pending StashDB matches.")
                            .footer(footer.justify_end().child(close));
                    };
                    let index = review.index;
                    let count = review.items.len();
                    let title = format!("Review Stash Matches · {} of {count}", index + 1);
                    for (id, label, to) in [
                        ("review-previous", "Previous", index.checked_sub(1)),
                        ("review-next", "Next", (index + 1 < count).then_some(index + 1)),
                    ] {
                        let view = view.clone();
                        footer = footer.child(Button::new(id).label(label).disabled(to.is_none())
                            .on_click(move |_, w, cx| {
                                if let Some(i) = to { view.update(cx, |s, cx| s.show(i, w, cx)); }
                            }));
                    }
                    footer = footer.child(div().flex_1()).child(close);
                    for (accept, label) in [(false, "Reject"), (true, "Accept")] {
                        let view = view.clone();
                        let id = item.photo.id;
                        let button = Button::new((label, id as usize)).label(label);
                        let button = if accept {
                            button.primary().disabled(review.loading || !review.verified)
                        } else { button.danger() };
                        footer = footer.child(button.on_click(move |_, w, cx| {
                            view.update(cx, |s, cx| s.decide(id, accept, w, cx));
                        }));
                    }
                    dialog.title(title).child(review.comparison(item, &view, window)).footer(footer)
                });
            });
        }).detach();
    }
}

impl Review {
    fn clear_images(&mut self, cx: &mut App) {
        self.stop.store(true, Ordering::Relaxed);
        for image in [self.poster.take(), self.cover.take()].into_iter().flatten() {
            cx.drop_image(image, None);
        }
    }

    fn show(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_images(cx);
        self.index = index.min(self.items.len().saturating_sub(1));
        self.stop = Arc::new(AtomicBool::new(false));
        self.error = None;
        self.loading = false;
        self.cover_label = "Select Load preview to request the StashDB cover.";
        window.refresh();
        let Some(item) = self.items.get(self.index) else { return };
        self.duration = item.scene_duration_ms;
        self.fingerprint_ms = item.fingerprint_duration_ms;
        self.verified = durations_match(item.duration_ms.unwrap_or(0), self.fingerprint_ms.unwrap_or(0), self.duration);
        if !self.verified {
            self.error = Some("Select Load preview to check the fingerprint and durations with StashDB before acceptance.".into());
        }
        if item.photo.missing {
            self.poster_label = "Local file missing";
            return;
        }
        self.poster_label = "Loading local poster…";
        let stop = self.stop.clone();
        let work = self.shared.videos.review_poster(&item.photo, stop.clone());
        cx.spawn_in(window, async move |this, cx| {
            let poster = work.await;
            let _ = this.update_in(cx, |s, window, _| {
                if stop.load(Ordering::Relaxed) { return; }
                s.poster = poster;
                s.poster_label = "Local poster unavailable";
                window.refresh();
            });
        }).detach();
    }

    fn load_cover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.index) else { return };
        if self.loading || self.cover.is_some() { return; }
        self.loading = true;
        self.cover_label = "Loading StashDB preview…";
        window.refresh();
        let id = item.stash_match.stash_scene_id.clone();
        let local_ms = item.duration_ms.unwrap_or(0);
        let local_hash = item.local_hash;
        let legacy = item.fingerprint_duration_ms.is_none();
        let lib = self.shared.lib.clone();
        let stop = self.stop.clone();
        let cancelled = stop.clone();
        let work = cx.background_executor().spawn(async move {
            let key = lib.get_setting(KEY_STASHDB_API_KEY, "").unwrap_or_default();
            if key.trim().is_empty() { return Err("No StashDB API key. Open the scene instead."); }
            let client = Client::new(&key).map_err(|_| "Cannot start the StashDB client.")?;
            let stopped = || cancelled.load(Ordering::Relaxed);
            let (scene, bytes) = client.review_preview(&id, &stopped)
                .map_err(|_| "Preview unavailable. Open the scene or try again.")?;
            let mut hit = local_hash.and_then(|hash| backfill::matching_fingerprint(hash, local_ms, &scene));
            let nearest_ms = local_hash.and_then(|hash| scene.phashes.iter()
                .min_by_key(|p| ((p.hash ^ hash).count_ones(), p.duration_ms.abs_diff(local_ms)))
                .map(|p| p.duration_ms));
            let mut reason = if !durations_match(local_ms, nearest_ms.unwrap_or(0), scene.duration_ms) {
                "A duration is missing or differs from the local video by more than two seconds."
            } else {
                "No fingerprint meets the distance and duration limits."
            };
            // Older versions chose the first candidate when several scenes tied.
            if legacy && hit.is_some() {
                reason = "StashDB did not return this scene as the unique closest match.";
                let hash = local_hash.ok_or("Missing local fingerprint.")?;
                let groups = client.find_cancellable(&[hash], &stopped).map_err(|_| "Cannot verify this candidate. Try again.")?;
                hit = groups.first().and_then(|group| backfill::best_match(hash, local_ms, group))
                    .filter(|(candidate, _, _)| candidate.id == id)
                    .map(|(_, distance, ms)| (distance, ms));
            }
            Ok((scene.duration_ms, hit, nearest_ms, reason, bytes.and_then(decode_cover)))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |s, window, _| {
                if stop.load(Ordering::Relaxed) { return; }
                s.loading = false;
                match result {
                    Ok((duration, hit, nearest_ms, reason, cover)) => {
                        s.duration = duration;
                        s.verified = hit.is_some();
                        s.fingerprint_ms = hit.map(|(_, ms)| ms).or(nearest_ms);
                        let current = &mut s.items[s.index];
                        current.scene_duration_ms = duration;
                        current.fingerprint_duration_ms = hit.map(|(_, ms)| ms);
                        if let Some((distance, _)) = hit {
                            current.stash_match.distance = Some(distance);
                            s.error = None;
                        } else {
                            s.error = Some(reason.into());
                        }
                        s.cover = cover;
                        s.cover_label = "No cover available. Open the scene for details.";
                    }
                    Err(message) => s.cover_label = message,
                }
                window.refresh();
            });
        }).detach();
    }

    fn decide(&mut self, id: i64, accept: bool, window: &mut Window, cx: &mut Context<Self>) {
        if accept && (!self.verified || self.loading) { return; }
        let Some(item) = self.items.get(self.index).filter(|p| p.photo.id == id) else { return };
        let result = self.shared.lib.review_stash_match(id, &item.stash_match.stash_scene_id, accept);
        match result {
            Ok(true) => {
                self.items.remove(self.index);
                self.show(self.index, window, cx);
                let _ = self.root.update(cx, |r, cx| {
                    if !accept { r.grid.update(cx, |g, cx| g.refresh_stash_matches(cx)); }
                    r.props.update(cx, |p, cx| p.refresh_stash_match(cx));
                });
            }
            Ok(false) => self.error = Some("This match changed. Reopen the review dialog.".into()),
            Err(e) => self.error = Some(format!("Cannot save your decision: {e}")),
        }
        window.refresh();
    }

    fn comparison(&self, item: &PendingMatch, view: &Entity<Self>, window: &Window) -> Div {
        let p = &item.photo;
        let m = &item.stash_match;
        let size = window.viewport_size();
        let narrow = f32::from(size.width) < 740.;
        let height = (f32::from(size.height) * 0.30).clamp(130., 270.);
        let column = |heading: &'static str, image: &Option<Preview>, message: &'static str| {
            let mut frame = div().w_full().h(px(height)).flex_shrink_0().rounded_md().overflow_hidden()
                .bg(rgb(0x141418)).flex().justify_center().items_center().text_color(rgb(0xbcbcc4));
            frame = match image {
                Some(image) => frame.child(img(image.clone()).size_full().object_fit(ObjectFit::Contain)),
                None => frame.child(div().px_3().child(message)),
            };
            div().min_w_0().overflow_hidden().flex().flex_col().gap_2().text_sm()
                .when(narrow, |d| d.w_full().flex_shrink_0())
                .when(!narrow, |d| d.flex_1())
                .child(div().font_weight(FontWeight::SEMIBOLD).child(heading)).child(frame)
        };
        let path = p.path.clone();
        let local = column("Local video", &self.poster, self.poster_label)
            .child(div().flex().child(Button::new("review-play").label("Play local video").disabled(p.missing)
                .on_click(move |_, _, cx| cx.open_with_system(std::path::Path::new(&path)))))
            .child(detail("Filename", p.filename.clone()))
            .child(detail("Duration", duration_label(item.duration_ms)))
            .child(detail("Video", format!("{} × {}  ·  {}", p.width, p.height, human_size(p.size))))
            .child(detail("Folder", std::path::Path::new(&p.path).parent()
                .map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default()));
        let view = view.clone();
        let url = format!("https://stashdb.org/scenes/{}", m.stash_scene_id);
        let remote = column("StashDB candidate", &self.cover, self.cover_label)
            .child(div().flex().flex_wrap().gap_2()
                .child(Button::new("review-cover").label("Load preview").disabled(self.loading || self.cover.is_some())
                    .on_click(move |_, window, cx| view.update(cx, |s, cx| s.load_cover(window, cx))))
                .child(Button::new("review-scene").label("Open scene").on_click(move |_, _, cx| cx.open_url(&url))))
            .child(detail("Title", m.title.clone().unwrap_or_default()))
            .child(detail("Scene duration", duration_label(self.duration)))
            .child(detail("Fingerprint duration", duration_label(self.fingerprint_ms)))
            .child(detail("Studio", m.studio.clone().unwrap_or_default()))
            .child(detail("Release date", m.release_date.clone().unwrap_or_default()))
            .child(detail("Performers", m.performers.join(", ")))
            .child(detail("Tags", m.tags.join(", ")));
        div().w_full().min_w_0().flex().flex_col().gap_3().flex_shrink_0()
            .when_some(self.error.clone(), |d, error| d.child(div().text_color(rgb(0xff8989)).child(error)))
            .when_some(m.distance, |d, n| d.child(div().text_sm().child(format!(
                "Fingerprint distance: {n} of 64 bits differ. Lower values indicate a closer match."
            ))))
            .child(div().w_full().min_w_0().flex().gap_4().when(narrow, |d| d.flex_col()).child(local).child(remote))
    }
}

fn detail(label: &'static str, value: String) -> Div {
    div().w_full().min_w_0().overflow_hidden().flex().flex_col()
        .child(div().text_xs().text_color(rgb(0xa0a0ac)).child(label))
        .child(if value.is_empty() { "—".to_string() } else { value })
}

fn decode_cover(bytes: Vec<u8>) -> Option<Preview> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(960, 540);
    Some(to_render_image(image.into_rgba8()))
}
