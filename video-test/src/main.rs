mod oxide;
mod ui;

use anyhow::{ensure, Context, Result};
use std::{path::Path, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Hardware,
    Software,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Hardware => "VA-API hardware",
            Self::Software => "CPU software",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Settings {
    mode: Mode,
    threads: Option<usize>,
    preview: Option<usize>,
    stats: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Hardware,
            threads: None,
            preview: None,
            stats: false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Timing {
    decode: f64,
    readback: f64,
    layout: f64,
    rgb: f64,
    worker: f64,
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

#[derive(Clone)]
struct Picture {
    timing: Timing,
    at: f64,
    size: [usize; 2],
    rgb: Vec<u8>,
}

impl Picture {
    fn save(&self, path: &Path) -> Result<()> {
        let file = std::fs::File::create_new(path)?;
        let mut encoder = png::Encoder::new(file, self.size[0] as u32, self.size[1] as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.rgb)?;
        writer.finish()?;
        Ok(())
    }
}

trait Decoder {
    fn duration(&self) -> f64;
    fn summary(&self) -> String;
    // Return the first frame at or after the target on the next read.
    // Use the last frame if the target is past the last timestamp.
    fn seek(&mut self, at: f64) -> Result<()>;
    fn next(&mut self, render: bool, cancelled: &dyn Fn() -> bool) -> Result<Option<Picture>>;
}

fn seek(d: &mut dyn Decoder, target: f64, cancel: &dyn Fn() -> bool) -> Result<(Picture, String)> {
    let start = Instant::now();
    d.seek(target)?;
    let p = d.next(true, cancel)?.context("No frame after seek")?;
    let msg = format!(
        "Seek {:.3} s → {:.3} s in {:.1} ms",
        target,
        p.at,
        start.elapsed().as_secs_f64() * 1000.
    );
    Ok((p, msg))
}

fn usage() -> (f64, i64) {
    // Linux returns the process peak in KiB.
    let mut data = std::mem::MaybeUninit::uninit();
    // SAFETY: getrusage initializes the structure on success.
    let r = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, data.as_mut_ptr()) != 0 {
            return (0., 0);
        }
        data.assume_init()
    };
    let seconds = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
    (
        seconds(r.ru_utime) + seconds(r.ru_stime),
        r.ru_maxrss / 1024,
    )
}

fn benchmark(d: &mut dyn Decoder, cancel: &dyn Fn() -> bool) -> Result<String> {
    let cpu = usage().0;
    let start = Instant::now();
    let mut n = 0;
    let mut last = None;
    let mut backwards = 0;
    let mut first = 0.;
    while let Some(p) = d.next(false, cancel)? {
        if n == 0 {
            first = p.at;
        }
        if last.is_some_and(|t| p.at < t) {
            backwards += 1;
        }
        n += 1;
        last = Some(p.at);
        if p.at - first >= 30. || n >= 3600 {
            break;
        }
    }
    ensure!(!cancel(), "Cancelled");
    let elapsed = start.elapsed().as_secs_f64();
    let span = last.context("No decoded frames")? - first;
    let (end, peak) = usage();
    let mut report=format!("{}\n{} frames in {:.2} s · {:.1} fps · {:.2}× real time\nCPU {:.0}% (100% per core) · process peak {} MiB · {} backward timestamps",d.summary(),n,elapsed,n as f64/elapsed,span/elapsed,100.*(end-cpu)/elapsed,peak,backwards);
    if d.duration() > 0. {
        for fraction in [0.1, 0.8, 0.25, 0.9, 0.1] {
            ensure!(!cancel(), "Cancelled");
            let target = d.duration() * fraction;
            report.push('\n');
            match seek(d, target, cancel) {
                Ok((_, msg)) => report.push_str(&msg),
                Err(e) => report.push_str(&format!("Seek {target:.3} s failed: {e:#}")),
            }
        }
    } else {
        report.push_str("\nUnknown duration. No seek test.");
    }
    Ok(report)
}

fn options(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<(Settings, bool, Vec<std::ffi::OsString>)> {
    let mut settings = Settings::default();
    let mut bench = false;
    let mut files = Vec::new();
    let mut flags = true;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if flags && arg == "--software" {
            settings.mode = Mode::Software;
        } else if flags && arg == "--stats" {
            settings.stats = true;
        } else if flags && (arg == "--preview" || arg == "--threads") {
            let value = args
                .next()
                .and_then(|s| s.to_str()?.parse::<usize>().ok())
                .filter(|v| *v > 0)
                .with_context(|| {
                    format!("{} requires a positive integer", arg.to_string_lossy())
                })?;
            if arg == "--preview" {
                settings.preview = Some(value);
            } else {
                ensure!(value <= 256, "Maximum thread count: 256");
                settings.threads = Some(value);
            }
        } else if flags && arg == "--bench" {
            bench = true;
        } else if flags && arg == "--" {
            flags = false;
        } else {
            ensure!(
                !flags || !arg.as_encoded_bytes().starts_with(b"-"),
                "Unknown option: {}",
                arg.to_string_lossy()
            );
            files.push(arg);
        }
    }
    ensure!(if bench {(1..=2).contains(&files.len())}else{files.len()<=1},"Usage: video-test [--software] [FILE] or video-test [--software] --bench FILE [SAMPLE.png]");
    ensure!(
        settings.threads.is_none() || settings.mode == Mode::Software,
        "Use --threads with --software"
    );
    ensure!(
        !bench || (!settings.stats && settings.preview.is_none()),
        "Use --stats and --preview in the GUI. The benchmark skips rendering."
    );
    Ok((settings, bench, files))
}

fn main() -> Result<()> {
    let (mode, bench, files) = options(std::env::args_os().skip(1))?;
    let mut args = files.into_iter();
    if bench {
        let path = args
            .next()
            .context("Usage: video-test --bench FILE [SAMPLE.png]")?;
        let mut d = oxide::open(Path::new(&path), mode)?;
        if let Some(out) = args.next() {
            d.next(true, &|| false)?
                .context("No video frame")?
                .save(Path::new(&out))?;
            d = oxide::open(Path::new(&path), mode)?;
        }
        println!("{}", benchmark(d.as_mut(), &|| false)?);
        Ok(())
    } else {
        ui::run(args.next().map(Into::into), mode)
    }
}

#[test]
fn decoder_selection() {
    assert_eq!(options([]).unwrap().0.mode, Mode::Hardware);
    for args in [
        ["--software", "--bench", "file.mkv"],
        ["--bench", "file.mkv", "--software"],
    ] {
        let (mode, bench, files) = options(args.map(Into::into)).unwrap();
        assert_eq!(mode.mode, Mode::Software);
        assert!(bench);
        assert_eq!(files.len(), 1);
    }
    assert!(options(["--sofware".into()]).is_err());
    let (cfg, _, files) = options(
        [
            "--stats",
            "--preview",
            "1080",
            "file.mkv",
            "--software",
            "--threads",
            "4",
        ]
        .map(Into::into),
    )
    .unwrap();
    assert!(cfg.stats);
    assert_eq!(cfg.preview, Some(1080));
    assert_eq!(cfg.threads, Some(4));
    assert_eq!(files.len(), 1);
    assert!(options(["--preview", "0"].map(Into::into)).is_err());
}
