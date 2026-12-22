mod ui;

use anyhow::{bail, ensure, Context, Result};
use pichouse_playback::{Command, Config, Frame, Playback, State, Status, ENGINE, LICENSES};
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const HELP:&str="alhazen-test [--stats] [--full | --preview HEIGHT] [--software] [--no-ffmpeg] [--no-audio] [--bench] [FILE]
Drop a local video into the window. Space pauses playback. Left and right seek five seconds.
Use --bench FILE for 30 seconds of real-time playback without a window or sound.
Use --licenses for the playback engine license and notices.";

#[derive(Default, Clone, Copy)]
struct Options {
    software: bool,
    no_ffmpeg: bool,
    no_audio: bool,
    stats: bool,
    bench: bool,
    full: bool,
    preview: Option<u32>,
}

impl Options {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Result<(Self, Option<PathBuf>)> {
        let mut cfg = Self::default();
        let mut args = args.into_iter();
        let mut path = None;
        let mut flags = true;
        while let Some(arg) = args.next() {
            match (flags, arg.to_str()) {
                (true, Some("--")) => flags = false,
                (true, Some("--software")) => cfg.software = true,
                (true, Some("--no-ffmpeg")) => cfg.no_ffmpeg = true,
                (true, Some("--no-audio")) => cfg.no_audio = true,
                (true, Some("--stats")) => cfg.stats = true,
                (true, Some("--bench")) => cfg.bench = true,
                (true, Some("--full")) => cfg.full = true,
                (true, Some("--preview")) => {
                    cfg.preview = Some(
                        args.next()
                            .and_then(|v| v.to_str()?.parse().ok())
                            .filter(|h| (1..=16384).contains(h))
                            .context("Use a preview height from 1 to 16384")?,
                    )
                }
                (true, Some("--help" | "-h")) => {
                    println!("{HELP}");
                    std::process::exit(0)
                }
                (true, Some("--licenses")) => {
                    println!("{LICENSES}");
                    std::process::exit(0)
                }
                (true, Some(s)) if s.starts_with('-') => bail!("Unknown option {s}\n{HELP}"),
                _ => ensure!(path.replace(PathBuf::from(arg)).is_none(), "{HELP}"),
            }
        }
        ensure!(
            !cfg.full || cfg.preview.is_none(),
            "Use either --full or --preview"
        );
        ensure!(!cfg.bench || path.is_some(), "Use --bench with a file");
        Ok((cfg, path))
    }

    fn size(self, window: Option<(u32, u32)>) -> Option<(u32, u32)> {
        if self.full {
            None
        } else {
            self.preview.map(|h| (16384, h)).or(window)
        }
    }

    fn config(self, window: Option<(u32, u32)>) -> Config {
        Config {
            max_output_size: self.size(window),
            software_only: self.software,
            disable_external_decoders: self.no_ffmpeg,
            disable_audio: self.no_audio || self.bench,
        }
    }
}

struct Session {
    player: Box<dyn Playback>,
    status: Status,
    frame: Option<Frame>,
    samples: VecDeque<(Instant, f64)>,
    warnings: VecDeque<String>,
    seeking: Option<(Instant, Duration)>,
    last_seek: String,
    lag: f64,
    upload_ms: f64,
    count: usize,
}

impl Session {
    fn open(path: PathBuf, config: Config) -> Result<Self> {
        Ok(Self::new(pichouse_playback::open(path, config)?))
    }
    fn new(player: Box<dyn Playback>) -> Self {
        Self {
            status: player.status(),
            player,
            frame: None,
            samples: VecDeque::new(),
            warnings: VecDeque::new(),
            seeking: None,
            last_seek: String::new(),
            lag: 0.,
            upload_ms: 0.,
            count: 0,
        }
    }
    fn seek(&mut self, seconds: f64) {
        if !self.status.seekable {
            return;
        }
        let mut to = Duration::from_secs_f64(seconds.max(0.));
        if let Some(end) = self.status.duration {
            to = to.min(end.saturating_sub(Duration::from_millis(1)));
        }
        self.seeking = Some((Instant::now(), to));
        self.samples.clear();
        self.player.command(Command::Seek(to));
    }
    fn toggle(&mut self) {
        match self.status.state {
            State::Playing | State::Buffering => self.player.command(Command::Pause),
            _ => {
                self.samples.clear();
                self.player.command(Command::Play);
            }
        }
    }
    fn tick(&mut self) -> Result<bool> {
        let update = self.player.poll()?;
        self.status = self.player.status();
        for w in update.warnings {
            eprintln!("{w}");
            if self.warnings.len() == 5 {
                self.warnings.pop_front();
            }
            self.warnings.push_back(w);
        }
        let Some(frame) = update.frame else {
            return Ok(false);
        };
        let pts = frame.pts.as_secs_f64();
        let now = Instant::now();
        self.lag = (self.status.position.as_secs_f64() - pts) * 1000.;
        if let Some((start, target)) = self.seeking.take() {
            self.last_seek = format!(
                "Seek {:.3} → {pts:.3} s in {:.1} ms",
                target.as_secs_f64(),
                start.elapsed().as_secs_f64() * 1000.
            );
        }
        if self.status.state == State::Playing {
            self.samples.push_back((now, pts));
            if self.samples.len() > 60 {
                self.samples.pop_front();
            }
        }
        self.count += 1;
        self.frame = Some(frame);
        Ok(true)
    }
    fn rates(samples: &VecDeque<(Instant, f64)>) -> (f64, f64) {
        match (samples.front(), samples.back()) {
            (Some((start, a)), Some((end, b))) if end > start => {
                let seconds = end.duration_since(*start).as_secs_f64();
                ((samples.len() - 1) as f64 / seconds, (b - a) / seconds)
            }
            _ => (0., 0.),
        }
    }
    fn report(&self) -> String {
        let stats = &self.status;
        let (fps, rate) = Self::rates(&self.samples);
        let (w, h) = stats.source_size.unwrap_or_default();
        let (ow, oh) = self.frame.as_ref().map(Frame::size).unwrap_or_default();
        let decoder = stats.decoder.unwrap_or("pending");
        let audio = if stats.audio_active {
            "active"
        } else {
            "inactive"
        };
        format!("{ENGINE} · {decoder} · conversion {} · {} · audio {audio}\n\
                {w}×{h} → {ow}×{oh} · {fps:.1} fps · {rate:.2}× · {} dropped · lag {:.1} ms · upload {:.2} ms\n{}",
                stats.conversion,stats.transfer,stats.dropped,self.lag,self.upload_ms,self.last_seek)
    }
}

fn bench(path: &Path, opts: Options) -> Result<()> {
    let mut session = Session::open(path.to_owned(), opts.config(None))?;
    session.player.command(Command::Play);
    let start = Instant::now();
    let mut first = None;
    loop {
        if session.tick()? {
            first.get_or_insert_with(Instant::now);
        }
        if session.status.state == State::Ended
            || first.is_some_and(|t| t.elapsed() >= Duration::from_secs(30))
        {
            break;
        }
        ensure!(
            start.elapsed() < Duration::from_secs(60),
            "Playback timed out"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    let elapsed = first.context("No video frames")?.elapsed().as_secs_f64();
    println!(
        "Headless playback without sound or texture uploads\n{}\n{} frames in {elapsed:.2} s",
        session.report(),
        session.count
    );
    Ok(())
}

fn main() -> Result<()> {
    let (opts, path) = Options::parse(std::env::args_os().skip(1))?;
    if opts.bench {
        bench(path.as_deref().unwrap(), opts)
    } else {
        ui::run(opts, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn substitute_player_handles_seek_and_frame_delivery() {
        use pichouse_playback::Update;
        use std::cell::Cell;

        #[derive(Default)]
        struct Substitute {
            state: Cell<State>,
            position: Cell<Duration>,
            ready: Cell<bool>,
        }
        impl Playback for Substitute {
            fn command(&self, command: Command) {
                match command {
                    Command::Play => self.state.set(State::Playing),
                    Command::Pause => self.state.set(State::Paused),
                    Command::Seek(t) => {
                        self.position.set(t);
                        self.ready.set(true);
                    }
                    _ => panic!("Unexpected command"),
                }
            }
            fn status(&self) -> Status {
                Status {
                    state: self.state.get(),
                    position: self.position.get(),
                    seekable: true,
                    duration: Some(Duration::from_secs(10)),
                    decoder: Some("substitute"),
                    ..Default::default()
                }
            }
            fn poll(&mut self) -> Result<Update> {
                Ok(Update {
                    frame: self.ready.replace(false).then(|| Frame {
                        width: 1,
                        height: 1,
                        bgra: [0, 0, 255, 255].into(),
                        pts: self.position.get(),
                    }),
                    ..Default::default()
                })
            }
        }
        let mut session = Session::new(Box::new(Substitute::default()));
        session.toggle();
        session.seek(5.);
        assert!(session.tick().unwrap());
        assert_eq!(session.status.state, State::Playing);
        assert_eq!(session.frame.as_ref().unwrap().pts, Duration::from_secs(5));
        assert!(session.report().contains("substitute"));
        assert!(!session.tick().unwrap());
        session.toggle();
        session.seek(20.);
        assert!(session.tick().unwrap());
        assert_eq!(session.status.state, State::Paused);
        assert_eq!(session.status.position, Duration::from_millis(9999));
    }
    #[test]
    fn frames_and_clock_rate_are_independent() {
        let start = Instant::now();
        let samples = (0..=20)
            .map(|i| (start + Duration::from_millis(i * 50), i as f64 / 20.))
            .collect();
        assert_eq!(Session::rates(&samples), (20., 1.));
        assert_eq!(Session::rates(&VecDeque::new()), (0., 0.));
    }
    #[test]
    fn software_excludes_hardware() {
        let (cfg, _) = Options::parse(["--software", "--no-ffmpeg"].map(Into::into)).unwrap();
        let config = cfg.config(None);
        assert!(config.software_only && config.disable_external_decoders);
    }
    #[test]
    fn preview_options() {
        let window = Some((820, 420));
        assert_eq!(Options::default().size(window), window);
        let (opts, _) = Options::parse(["--preview", "1080"].map(Into::into)).unwrap();
        assert_eq!(opts.size(window), Some((16384, 1080)));
        assert!(Options::parse(["--preview", "0"].map(Into::into)).is_err());
        assert!(Options::parse(["--bench"].map(Into::into)).is_err());
    }
}
