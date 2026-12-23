use super::*;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use std::time::Instant;

const IDLE: Duration = Duration::from_secs(3);
const SKIP: Duration = Duration::from_secs(5);
const RANGE: f32 = 100_000.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sound {
    volume: f32,
    muted: bool,
}

impl Default for Sound {
    fn default() -> Self {
        Self {
            volume: 1.,
            muted: false,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    pub pts: Option<Duration>,
    pub resume: Option<Duration>,
    pub state: State,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub seekable: bool,
    pub audio: bool,
}

// Keep only the latest request of each kind while the worker opens a file.
#[derive(Default)]
pub(super) struct Pending {
    pub playing: Option<bool>,
    pub seek: Option<(u64, Duration, Instant)>,
    pub sound: Option<Sound>,
}

impl Pending {
    pub fn apply(self, player: &dyn Playback) -> Option<(u64, Duration, Instant)> {
        if let Some(s) = self.sound {
            player.command(Command::Volume(s.volume));
            player.command(Command::Mute(s.muted));
        }
        if self.playing == Some(false) {
            player.command(Command::Pause);
        }
        if let Some((_, target, _)) = self.seek {
            player.command(Command::Seek(target));
        }
        if self.playing == Some(true) {
            player.command(Command::Play);
        }
        self.seek
    }
}

fn clock(t: Duration) -> String {
    let s = t.as_secs();
    if s < 3600 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

fn clamp_seek(target: Duration, end: Option<Duration>) -> Duration {
    end.map_or(target, |d| {
        target.min(d.saturating_sub(Duration::from_millis(1)))
    })
}

pub(super) struct Controls {
    pub pending: Arc<Mutex<Pending>>,
    pub generation: u64,
    pub sound: Sound,
    pub progress: Progress,
    timeline: Entity<SliderState>,
    volume: Entity<SliderState>,
    preview: Option<Duration>,
    pub last_input: Instant,
    hover: bool,
    _subscriptions: Vec<Subscription>,
}

impl Controls {
    pub fn new(sound: Sound, window: &mut Window, cx: &mut Context<Video>) -> Self {
        let timeline = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(RANGE)
                .step(1.)
                .default_value(0.)
        });
        let volume = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(sound.volume * 100.)
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &timeline,
                window,
                |video, _, event: &SliderEvent, window, cx| {
                    let c = &mut video.controls;
                    let Some(duration) = c.progress.duration else {
                        return;
                    };
                    match event {
                        SliderEvent::Change(v) => {
                            let fraction = (v.start() / RANGE).clamp(0., 1.);
                            let time = duration.mul_f64(fraction as f64);
                            c.preview = Some(time);
                            video
                                .previews
                                .request(fraction, clamp_seek(time, Some(duration)));
                        }
                        SliderEvent::Release(v) => {
                            c.preview = None;
                            if !video
                                .previews
                                .bounds
                                .get()
                                .contains(&window.mouse_position())
                            {
                                video.previews.hide();
                            }
                            c.seek(duration.mul_f64((v.start() / RANGE) as f64));
                            video.focus.focus(window, cx);
                        }
                    }
                    c.last_input = Instant::now();
                    cx.notify();
                },
            ),
            cx.subscribe_in(
                &volume,
                window,
                |video, _, event: &SliderEvent, window, cx| {
                    match event {
                        SliderEvent::Change(v) => video.controls.set_volume(v.start() / 100.),
                        SliderEvent::Release(_) => video.focus.focus(window, cx),
                    }
                    video.controls.last_input = Instant::now();
                    cx.notify();
                },
            ),
        ];
        let pending = Arc::new(Mutex::new(Pending {
            sound: Some(sound),
            playing: Some(true),
            seek: None,
        }));
        Self {
            pending,
            sound,
            generation: 0,
            progress: Progress::default(),
            timeline,
            volume,
            preview: None,
            hover: false,
            last_input: Instant::now(),
            _subscriptions: subscriptions,
        }
    }

    pub fn update(&mut self, progress: Progress, window: &mut Window, cx: &mut Context<Video>) {
        self.progress = progress;
        if self.preview.is_none() && self.visible() {
            self.sync_slider(window, cx);
        }
    }

    fn sync_slider(&self, window: &mut Window, cx: &mut Context<Video>) {
        if let Some(duration) = self.progress.duration.filter(|d| !d.is_zero()) {
            let fraction = self.progress.position.as_secs_f64() / duration.as_secs_f64();
            self.timeline.update(cx, |st, cx| {
                st.set_value(fraction.min(1.) as f32 * RANGE, window, cx)
            });
        }
    }

    fn visible(&self) -> bool {
        self.progress.state != State::Playing
            || self.hover
            || self.preview.is_some()
            || self.last_input.elapsed() < IDLE
    }

    fn seek(&mut self, target: Duration) {
        if !self.progress.seekable {
            return;
        }
        let target = clamp_seek(target, self.progress.duration);
        self.progress.pts = None;
        self.generation += 1;
        self.progress.position = target;
        let mut commands = self.pending.lock().unwrap();
        commands.seek = Some((self.generation, target, Instant::now()));
        if self.progress.state == State::Ended {
            commands.playing = Some(true);
            self.progress.state = State::Buffering;
        }
    }

    fn set_volume(&mut self, volume: f32) {
        self.sound.volume = volume.clamp(0., 1.);
        self.sound.muted = false;
        self.pending.lock().unwrap().sound = Some(self.sound);
    }
}

pub enum VideoEvent {
    Fullscreen,
    SavedFrame(i64),
}
impl EventEmitter<VideoEvent> for Video {}

impl Video {
    pub fn key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if matches!(key, "save-frame" | "choose-poster" | "auto-poster") {
            self.frame_action(key, cx);
            self.focus.focus(window, cx);
            return true;
        }
        let c = &mut self.controls;
        match key {
            "j" | "l" if c.progress.resume.is_some() => return true,
            "resume" | "start" | "space" | "k" if c.progress.resume.is_some() => {
                let target = c.progress.resume.take().unwrap();
                if key != "start" {
                    c.seek(target);
                }
                c.pending.lock().unwrap().playing = Some(true);
                c.progress.state = State::Buffering;
                self.focus.focus(window, cx);
            }
            "space" | "k" => {
                let mut p = c.pending.lock().unwrap();
                let playing = p
                    .playing
                    .unwrap_or(!matches!(c.progress.state, State::Paused | State::Ended));
                p.playing = Some(!playing);
                c.progress.state = if playing {
                    State::Paused
                } else {
                    State::Buffering
                };
            }
            "j" => c.seek(c.progress.position.saturating_sub(SKIP)),
            "l" => c.seek(c.progress.position.saturating_add(SKIP)),
            "m" => {
                c.sound.muted = !c.sound.muted;
                c.pending.lock().unwrap().sound = Some(c.sound);
            }
            "up" | "down" => {
                c.set_volume(c.sound.volume + if key == "up" { 0.05 } else { -0.05 });
                c.volume
                    .update(cx, |st, cx| st.set_value(c.sound.volume * 100., window, cx));
            }
            "f" | "f11" => cx.emit(VideoEvent::Fullscreen),
            _ => return false,
        }
        c.last_input = Instant::now();
        cx.notify();
        true
    }

    pub(super) fn motion(
        &mut self,
        _: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = &mut self.controls;
        let hidden = !c.visible();
        c.last_input = Instant::now();
        if hidden {
            c.sync_slider(window, cx);
            cx.notify();
        }
    }

    fn timeline(&self, duration: Duration, cx: &Context<Self>) -> impl IntoElement {
        let bounds = self.previews.bounds.clone();
        let width = f32::from(bounds.get().size.width);
        let popup = self.previews.pointer.map(|(fraction, time)| {
            let w = width.min(320.);
            let left = (width * fraction - w / 2.).clamp(0., width - w);
            div()
                .absolute()
                .bottom(px(30.))
                .left(px(left))
                .w(px(w))
                .rounded_md()
                .overflow_hidden()
                .bg(rgb(0x18181c))
                .text_center()
                .when_some(self.previews.image(time), |d, image| {
                    d.child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(w * 9. / 16.))
                            .bg(rgb(0x000000))
                            .child(
                                img(image)
                                    .absolute()
                                    .inset_0()
                                    .size_full()
                                    .object_fit(ObjectFit::Contain),
                            ),
                    )
                })
                .child(clock(time))
        });
        div()
            .id("video-timeline")
            .relative()
            .w_full()
            .h_6()
            .on_mouse_move(cx.listener(move |v, event: &MouseMoveEvent, _, cx| {
                let b = v.previews.bounds.get();
                if b.size.width > px(0.) && b.contains(&event.position) {
                    let fraction = ((event.position.x - b.left()) / b.size.width).clamp(0., 1.);
                    let time = clamp_seek(duration.mul_f64(fraction as f64), Some(duration));
                    v.previews.request(fraction, time);
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|v, inside: &bool, _, cx| {
                if !inside && v.controls.preview.is_none() {
                    v.previews.hide();
                    cx.notify();
                }
            }))
            .child(
                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .child(Slider::new(&self.controls.timeline).horizontal())
            .children(popup)
    }

    pub(super) fn bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let c = &self.controls;
        if !c.visible() || self.failed {
            return None;
        }
        let p = c.progress;
        let button = |key: &'static str, label: &str| {
            div()
                .id(key)
                .px_2()
                .py_1()
                .rounded_sm()
                .bg(rgb(0x333338))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(0x43434c)))
                .on_click(cx.listener(move |v, _, window, cx| {
                    v.key(key, window, cx);
                }))
                .child(label.to_owned())
        };
        let label = match p.state {
            State::Paused => "Play",
            State::Ended => "Replay",
            _ => "Pause",
        };
        let time = format!(
            "{} / {}",
            clock(c.preview.unwrap_or(p.position)),
            p.duration.map(clock).unwrap_or_else(|| "--:--".into())
        );
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .text_sm()
                .text_color(rgb(0xeeeeee))
                .child(
                    div()
                        .id("playback-controls")
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .bg(rgba(0x18181cee))
                        .on_hover(cx.listener(|v, hover: &bool, _, cx| {
                            v.controls.hover = *hover;
                            v.controls.last_input = Instant::now();
                            cx.notify();
                        }))
                        .when_some(
                            p.duration
                                .filter(|d| p.resume.is_none() && p.seekable && !d.is_zero()),
                            |d, duration| d.child(self.timeline(duration, cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .flex_wrap()
                                .map(|d| match p.resume {
                                    Some(t) => d
                                        .child(button("resume", &format!("Resume at {}", clock(t))))
                                        .child(button("start", "Start from beginning")),
                                    None => d.child(button("space", label)),
                                })
                                .child(time)
                                .when(p.pts.is_some() && !self.busy, |d| {
                                    d.child(button("save-frame", "Save frame"))
                                        .child(button("choose-poster", "Set thumbnail"))
                                        .child(button("auto-poster", "Auto thumbnail"))
                                })
                                .when(p.state == State::Buffering, |d| d.child("Buffering…"))
                                .child(div().flex_1())
                                .when(p.audio, |d| {
                                    d.child(button(
                                        "m",
                                        if c.sound.muted { "Unmute" } else { "Mute" },
                                    ))
                                    .child(
                                        div()
                                            .w(px(100.))
                                            .child(Slider::new(&c.volume).horizontal()),
                                    )
                                })
                                .child(button(
                                    "f",
                                    if self.fullscreen {
                                        "Exit full screen"
                                    } else {
                                        "Full screen"
                                    },
                                )),
                        )
                        .when_some(self.notice.clone(), |d, text| {
                            d.child(div().truncate().child(text))
                        }),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_seek, clock, Duration};
    #[test]
    fn time_and_seek_limits() {
        let end = Duration::from_secs(3901);
        assert_eq!(clock(end), "1:05:01");
        assert_eq!(clock(Duration::from_secs(3)), "0:03");
        assert_eq!(clamp_seek(end, Some(end)), end - Duration::from_millis(1));
        assert_eq!(clamp_seek(end, Some(Duration::ZERO)), Duration::ZERO);
        assert_eq!(clamp_seek(end, None), end);
    }
}
