mod hevc;
mod ui;

use alhazen_core::{
    audio::AudioOutputConfig, backend::Registry, ffmpeg::FfmpegCliBackend, Player, PlayerConfig,
    PlayerEvent, PlayerState, Source, VideoFrame,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::VecDeque,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const HELP:&str="alhazen-test [--stats] [--full | --preview HEIGHT] [--software] [--no-ffmpeg] [--no-audio] [--bench] [FILE]
Drop a local video into the window. Space pauses playback. Left and right seek five seconds.
Use --bench FILE for 30 seconds of real-time playback without a window or sound.
Use --licenses for the Alhazen license and notices.";
const LICENSES: &str = concat!(include_str!("../NOTICE"), "\n", include_str!("../LICENSE"));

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

    fn config(self, window: Option<(u32, u32)>) -> PlayerConfig {
        let mut cfg = PlayerConfig {
            max_output_size: self.size(window),
            prefer_hardware: !self.software,
            ..Default::default()
        };
        cfg.ffmpeg.enabled = !self.no_ffmpeg;
        cfg.ffmpeg.hwaccel = !self.software;
        if self.no_audio || self.bench {
            cfg.audio_output = AudioOutputConfig::Disabled;
        }
        // A backend preference alone still permits VA-API as a fallback.
        if self.software {
            let mut registry = Registry::empty_with_native();
            if cfg.ffmpeg.enabled {
                registry.register(Arc::new(FfmpegCliBackend::new(cfg.ffmpeg.clone())));
            }
            cfg.registry = Some(Arc::new(registry));
        }
        cfg
    }
}

struct Session {
    player: Player,
    frame: Option<VideoFrame>,
    samples: VecDeque<(Instant, f64)>,
    warnings: VecDeque<String>,
    seeking: Option<(Instant, Duration)>,
    last_seek: String,
    lag: f64,
    upload_ms: f64,
    count: usize,
}

impl Session {
    fn open(path: PathBuf, mut config: PlayerConfig) -> Result<Self> {
        let adapter = hevc::Hevc::install(&mut config);
        let player = Player::open(Source::File(path), config).map_err(|error| {
            let error = anyhow::Error::new(error);
            match adapter.failure() {
                Some(reason) => error.context(reason),
                None => error,
            }
        })?;
        let mut warnings = VecDeque::new();
        if let Some(reason) = adapter.failure() {
            eprintln!("{reason}");
            warnings.push_back(reason);
        }
        ensure!(player.has_video(), "No video track");
        Ok(Self {
            player,
            frame: None,
            samples: VecDeque::new(),
            warnings,
            seeking: None,
            last_seek: String::new(),
            lag: 0.,
            upload_ms: 0.,
            count: 0,
        })
    }
    fn seek(&mut self, seconds: f64) {
        if !self.player.is_seekable() {
            return;
        }
        let mut to = Duration::from_secs_f64(seconds.max(0.));
        if let Some(end) = self.player.duration() {
            to = to.min(end.saturating_sub(Duration::from_millis(1)));
        }
        self.seeking = Some((Instant::now(), to));
        self.samples.clear();
        self.player.seek(to);
    }
    fn toggle(&mut self) {
        match self.player.state() {
            PlayerState::Playing | PlayerState::Buffering => self.player.pause(),
            _ => {
                self.samples.clear();
                self.player.play();
            }
        }
    }
    fn tick(&mut self) -> Result<bool> {
        let mut ready = false;
        for event in self.player.events().try_iter() {
            match event {
                PlayerEvent::Error(e) => bail!("{e}"),
                PlayerEvent::Warning(w) => {
                    eprintln!("{w}");
                    if self.warnings.len() == 5 {
                        self.warnings.pop_front();
                    }
                    self.warnings.push_back(w);
                }
                PlayerEvent::FrameReady => ready = true,
                _ => (),
            }
        }
        if let PlayerState::Error(e) = self.player.state() {
            bail!("{e}");
        }
        let Some(frame) = self.player.current_frame() else {
            return Ok(false);
        };
        if !ready
            && self
                .frame
                .as_ref()
                .is_some_and(|old| old.pts() == frame.pts() && old.size() == frame.size())
        {
            return Ok(false);
        }
        let pts = frame.pts().as_secs_f64();
        let now = Instant::now();
        self.lag = (self.player.position().as_secs_f64() - pts) * 1000.;
        if let Some((start, target)) = self.seeking.take() {
            self.last_seek = format!(
                "Seek {:.3} → {pts:.3} s in {:.1} ms",
                target.as_secs_f64(),
                start.elapsed().as_secs_f64() * 1000.
            );
        }
        if self.player.state() == PlayerState::Playing {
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
        let stats = self.player.stats();
        let (fps, rate) = Self::rates(&self.samples);
        let (w, h) = self.player.video_size().unwrap_or_default();
        let (ow, oh) = self
            .frame
            .as_ref()
            .map(VideoFrame::size)
            .unwrap_or_default();
        let decoder = stats.video_backend.unwrap_or("pending");
        let audio = if self.player.has_audio() {
            "active"
        } else {
            "inactive"
        };
        format!("Alhazen 0.9.1 · {decoder} · conversion {} · {:?} · audio {audio}\n\
                {w}×{h} → {ow}×{oh} · {fps:.1} fps · {rate:.2}× · {} dropped · lag {:.1} ms · upload {:.2} ms\n{}",
                stats.conversion,stats.hdr,stats.frames_dropped,self.lag,self.upload_ms,self.last_seek)
    }
}

fn bench(path: &Path, opts: Options) -> Result<()> {
    let mut session = Session::open(path.to_owned(), opts.config(None))?;
    session.player.play();
    let start = Instant::now();
    let mut first = None;
    loop {
        if session.tick()? {
            first.get_or_insert_with(Instant::now);
        }
        if session.player.state() == PlayerState::Ended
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
        assert!(!config.ffmpeg.hwaccel);
        assert_eq!(config.registry.unwrap().names(), ["native"]);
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
