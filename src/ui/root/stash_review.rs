//! Compare one local video with one pending StashDB scene.

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, WindowExt};
use gpui_kit::prelude::*;
use gpui_kit::*;
use pichouse::{db::PendingMatch, stashbox::client::Client};
use pichouse::stashbox::{backfill, durations_match, Provider};

use super::Root;
use crate::{Shared, grid_cell::duration_label, properties::human_size, thumbs::to_render_image};

type Preview = Arc<RenderImage>;

struct Review {
    shared: Arc<Shared>,
    root: WeakEntity<Root>,
    items: Vec<Vec<PendingMatch>>,
    index: usize,
    candidate: usize,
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
    pub(super) fn open_stash_review(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let lib = self.shared.lib.clone();
        let work = cx.background_executor().spawn(async move { lib.pending_stash_matches(provider) });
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
                        shared: r.shared.clone(), root: owner, items, index: 0, candidate: 0,
                        stop: Arc::new(AtomicBool::new(false)), poster: None, poster_label: "",
                        cover: None, cover_label: "", duration: None, fingerprint_ms: None,
                        verified: false, loading: false, error: None,
                    }
                });
                view.update(cx, |review, cx| review.show(0, 0, window, cx));
                window.open_dialog(cx, move |dialog, window, cx| {
                    let review = view.read(cx);
                    let mut footer = div().w_full().min_w_0().flex().flex_wrap().gap_2().items_center();
                    let close = Button::new("review-close").label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx));
                    let dialog = dialog.centered().w(px(1000.0));
                    let Some(item) = review.current() else {
                        return dialog.title(format!("Review {} Matches", provider.name())).child("No pending matches.")
                            .footer(footer.justify_end().child(close));
                    };
                    let index = review.index;
                    let count = review.items.len();
                    let choices = review.items[index].len();
                    let title = format!("Review {} Matches · Video {} of {count}", provider.name(), index + 1);
                    for (id, label, to) in [
                        ("review-previous", "Previous video", index.checked_sub(1)),
                        ("review-next", "Next video", (index + 1 < count).then_some(index + 1)),
                    ] {
                        let view = view.clone();
                        footer = footer.child(Button::new(id).label(label).disabled(to.is_none())
                            .on_click(move |_, w, cx| {
                                if let Some(i) = to { view.update(cx, |s, cx| s.show(i, 0, w, cx)); }
                            }));
                    }
                    footer = footer.child(div().flex_1()).child(close);
                    let reject = if choices > 1 { "Reject all" } else { "Reject" };
                    let replacing = item.replacing.as_ref().map(|(old, _)| *old);
                    let accept_label = if replacing.is_some() { "Replace metadata…" } else { "Accept" };
                    for (accept, label) in [(false, reject), (true, accept_label)] {
                        let view = view.clone();
                        let id = item.photo.id;
                        let scene_id = item.stash_match.stash_scene_id.clone();
                        let button = Button::new((label, id as usize)).label(label);
                        let button = if accept {
                            button.primary().disabled(review.loading || !review.verified)
                        } else { button.danger() };
                        footer = footer.child(button.on_click(move |_, w, cx| {
                            if let (true, Some(old)) = (accept, replacing) {
                                let view = view.clone();
                                let scene_id = scene_id.clone();
                                crate::sidebar_dialogs::confirm_dialog(w, cx, "Replace video metadata?",
                                    format!("Replace the current {} metadata with this {} scene? This removes the current title, studio, date, performers and scene tags. Your library tags stay unchanged.", old.name(), provider.name()),
                                    "Replace", std::rc::Rc::new(move |window, cx| {
                                        view.update(cx, |s, cx| s.decide(id, &scene_id, true, true, window, cx));
                                    }));
                            } else {
                                view.update(cx, |s, cx| s.decide(id, &scene_id, accept, false, w, cx));
                            }
                        }));
                    }
                    dialog.title(title).child(review.comparison(item, &view, window)).footer(footer)
                });
            });
        }).detach();
    }
}

impl Review {
    fn current(&self) -> Option<&PendingMatch> {
        self.items.get(self.index)?.get(self.candidate)
    }

    fn clear_images(&mut self, cx: &mut App) {
        self.stop.store(true, Ordering::Relaxed);
        for image in [self.poster.take(), self.cover.take()].into_iter().flatten() {
            cx.drop_image(image, None);
        }
    }

    fn show(&mut self, index: usize, candidate: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_images(cx);
        self.index = index.min(self.items.len().saturating_sub(1));
        self.candidate = candidate;
        self.stop = Arc::new(AtomicBool::new(false));
        self.error = None;
        self.loading = false;
        self.cover_label = "Select Load preview to request the scene cover.";
        window.refresh();
        let Some(item) = self.items.get(self.index).and_then(|group| group.get(candidate)) else { return };
        self.duration = item.scene_duration_ms;
        self.fingerprint_ms = item.fingerprint_duration_ms;
        self.verified = item.stash_match.source == "stash_local" || durations_match(item.duration_ms.unwrap_or(0), self.fingerprint_ms.unwrap_or(0), self.duration);
        if self.fingerprint_ms.is_none() {
            self.cover_label = "Check candidates before loading the preview.";
            self.error = Some(format!("Select Check candidates to send this fingerprint to {} again.", item.stash_match.provider.name()));
        } else if !self.verified {
            self.error = Some("The current fingerprint or duration does not match. Check the preview before acceptance.".into());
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

    fn recheck(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current().cloned() else { return };
        let (Some(hash), Some(ms)) = (item.local_hash, item.duration_ms.filter(|&v| v > 0)) else {
            self.error = Some("A local fingerprint and duration are required.".into());
            window.refresh();
            return;
        };
        self.loading = true;
        self.error = None;
        self.cover_label = "Checking candidates…";
        let provider = item.stash_match.provider;
        window.refresh();
        let lib = self.shared.lib.clone();
        let stop = self.stop.clone();
        let cancelled = stop.clone();
        let work = cx.background_executor().spawn(async move {
            let key = lib.get_setting(provider.api_key_setting(), "").unwrap_or_default();
            if key.trim().is_empty() { return Err("No API key for this service."); }
            let groups = Client::new(provider, &key).and_then(|client| {
                client.find_cancellable(&[hash], &|| cancelled.load(Ordering::Relaxed))
            }).map_err(|_| "Cannot check candidates. Try again.")?;
            Ok(backfill::best_candidates(hash, ms, &groups[0]))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |s, window, cx| {
                if stop.load(Ordering::Relaxed) { return; }
                s.loading = false;
                let refreshed = result.and_then(|choices| s.shared.lib.recheck_stash_candidates(&item, &choices)
                    .map_err(|_| "Cannot save the candidates.")?.ok_or("This match changed. Reopen the dialog."));
                match refreshed {
                    Ok(group) => {
                        if group.is_empty() { s.items.remove(s.index); } else { s.items[s.index] = group; }
                        s.show(s.index, 0, window, cx);
                        s.refresh_library(cx);
                    }
                    Err(message) => { s.cover_label = message; window.refresh(); }
                }
            });
        }).detach();
    }

    fn load_cover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(self.index).and_then(|g| g.get(self.candidate)) else { return };
        if self.loading || self.cover.is_some() { return; }
        if item.fingerprint_duration_ms.is_none() { return self.recheck(window, cx); }
        self.loading = true;
        self.cover_label = "Loading scene preview…";
        window.refresh();
        let id = item.stash_match.stash_scene_id.clone();
        let provider = item.stash_match.provider;
        let local_import = item.stash_match.source == "stash_local";
        let local_ms = item.duration_ms.unwrap_or(0);
        let local_hash = item.local_hash;
        let lib = self.shared.lib.clone();
        let stop = self.stop.clone();
        let cancelled = stop.clone();
        let work = cx.background_executor().spawn(async move {
            let key = lib.get_setting(provider.api_key_setting(), "").unwrap_or_default();
            if key.trim().is_empty() { return Err("No API key for this service. Select Open scene."); }
            let client = Client::new(provider, &key).map_err(|_| "Cannot start the client.")?;
            let stopped = || cancelled.load(Ordering::Relaxed);
            let (scene, bytes) = client.review_preview(&id, &stopped)
                .map_err(|_| "Preview unavailable. Open the scene or try again.")?;
            let hit = local_hash.and_then(|hash| backfill::matching_fingerprint(hash, local_ms, &scene));
            let nearest_ms = local_hash.and_then(|hash| scene.phashes.iter()
                .min_by_key(|p| ((p.hash ^ hash).count_ones(), p.duration_ms.abs_diff(local_ms)))
                .map(|p| p.duration_ms));
            let reason = if !durations_match(local_ms, nearest_ms.unwrap_or(0), scene.duration_ms) {
                "A duration is missing or differs from the local video by more than two seconds."
            } else {
                "No fingerprint meets the distance and duration limits."
            };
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
                        s.cover = cover;
                        s.cover_label = "No cover available. Open the scene for details.";
                        if local_import { window.refresh(); return; }
                        s.verified = hit.is_some();
                        s.fingerprint_ms = hit.map(|(_, ms)| ms).or(nearest_ms);
                        let current = &mut s.items[s.index][s.candidate];
                        current.scene_duration_ms = duration;
                        current.fingerprint_duration_ms = Some(hit.map_or(0, |(_, ms)| ms));
                        if let Some((distance, _)) = hit {
                            current.stash_match.distance = Some(distance);
                            s.error = None;
                        } else {
                            s.error = Some(reason.into());
                        }
                    }
                    Err(message) => s.cover_label = message,
                }
                window.refresh();
            });
        }).detach();
    }

    fn refresh_library(&self, cx: &mut Context<Self>) {
        let _ = self.root.update(cx, |r, cx| {
            r.grid.update(cx, |g, cx| g.refresh_stash_matches(cx));
            r.props.update(cx, |p, cx| p.refresh_stash_match(cx));
        });
    }

    fn decide(&mut self, id: i64, scene_id: &str, accept: bool, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if accept && (!self.verified || self.loading) { return; }
        let Some(item) = self.current().filter(|p| p.photo.id == id && p.stash_match.stash_scene_id == scene_id) else { return };
        let result = self.shared.lib.review_pending(item, accept, replace);
        match result {
            Ok(true) => {
                self.items.remove(self.index);
                self.show(self.index, 0, window, cx);
                self.refresh_library(cx);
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
        let count = self.items[self.index].len();
        let index = self.index;
        let mut navigation = div().flex().flex_wrap().items_center().gap_2()
            .child(format!("Candidate {} of {count}", self.candidate + 1));
        for (id, label, to) in [
            ("candidate-prev", "Previous candidate", self.candidate.checked_sub(1)),
            ("candidate-next", "Next candidate", (self.candidate + 1 < count).then_some(self.candidate + 1)),
        ] {
            let view = view.clone();
            navigation = navigation.child(Button::new(id).label(label).disabled(to.is_none())
                .on_click(move |_, window, cx| {
                    if let Some(candidate) = to { view.update(cx, |s, cx| s.show(index, candidate, window, cx)); }
                }));
        }
        let view = view.clone();
        let preview = if item.fingerprint_duration_ms.is_none() { "Check candidates" } else { "Load preview" };
        let url = format!("https://{}/scenes/{}", m.provider.host(), m.stash_scene_id);
        let heading = match m.provider { Provider::StashDb => "StashDB candidate", Provider::FansDb => "FansDB candidate" };
        let remote = column(heading, &self.cover, self.cover_label)
            .child(div().flex().flex_wrap().gap_2()
                .child(Button::new("review-cover").label(preview).disabled(self.loading || self.cover.is_some())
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
            .when_some(item.replacing.as_ref(), |d, (old, _)| d.child(div().text_color(rgb(0xffbf64))
                .child(format!("This video has {} metadata. Accepting this {} scene will replace it. Rejecting it keeps the current metadata.", old.name(), m.provider.name()))))
            .when(count > 1, |d| d.child(navigation))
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
