//! Optional measurements on the playback worker. These exclude the display compositor.
use pichouse_playback::{State, Status};
use std::time::{Duration, Instant};

pub(super) struct Stats {
    file: i64,
    start: Instant,
    cpu: f64,
    last: Instant,
    frames: u64,
    dropped: u64,
    decoder: Option<&'static str>,
    audio: bool,
    pub replaced: u64,
    pub seek: Option<(Duration, Instant)>,
}

fn process_seconds() -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: The kernel writes one timespec into this local variable.
    if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) } != 0 {
        return f64::NAN;
    }
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

fn rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            let value = text.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
            value.split_whitespace().next()?.parse::<f64>().ok()
        })
        .unwrap_or(f64::NAN)
        / 1024.
}

impl Stats {
    pub fn new(file: i64) -> Option<Self> {
        log::log_enabled!(log::Level::Info).then(|| Self {
            file,
            start: Instant::now(),
            cpu: process_seconds(),
            last: Instant::now(),
            frames: 0,
            dropped: 0,
            decoder: None,
            audio: false,
            replaced: 0,
            seek: None,
        })
    }

    pub fn ready(&mut self, pts: Duration) {
        self.frames += 1;
        if let Some((target, at)) = self.seek.take() {
            log::info!(
                "video-stats file={} seek={target:?} pts={pts:?} seek_ms={:.1}",
                self.file,
                at.elapsed().as_secs_f64() * 1000.
            );
        }
    }

    pub fn sample(&mut self, status: &Status) {
        self.dropped = status.dropped;
        self.decoder = status.decoder;
        self.audio = status.audio_active;
        if status.state == State::Ended || self.last.elapsed() >= Duration::from_secs(5) {
            self.report();
            self.last = Instant::now();
        }
    }

    fn report(&self) {
        let seconds = self.start.elapsed().as_secs_f64().max(0.001);
        let cpu = (process_seconds() - self.cpu) * 100. / seconds;
        log::info!("video-stats file={} decoder={} audio={} elapsed={seconds:.2}s frames={} dropped={} replaced={} cpu={cpu:.1}% rss={:.1}MiB",
            self.file, self.decoder.unwrap_or("unknown"), self.audio, self.frames, self.dropped, self.replaced, rss_mib());
    }
}

impl Drop for Stats {
    fn drop(&mut self) {
        if self.frames > 0 && self.last.elapsed() > Duration::from_millis(100) {
            self.report();
        }
    }
}
