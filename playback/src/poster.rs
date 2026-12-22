use crate::{Command, Config, Frame, Playback, State};
use anyhow::{ensure, Result};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Extract one silent poster on the caller's worker thread.
pub fn poster(path: &Path, cancelled: impl Fn() -> bool) -> Result<Frame> {
    let mut player = crate::open(
        path.to_owned(),
        Config {
            disable_audio: true,
            max_output_size: Some((640, 640)),
            ..Default::default()
        },
    )?;
    extract(player.as_mut(), cancelled)
}

fn extract(player: &mut dyn Playback, cancelled: impl Fn() -> bool) -> Result<Frame> {
    let status = player.status();
    let target = status
        .duration
        .filter(|d| status.seekable && *d >= Duration::from_secs(1))
        .map(|d| (d / 10).min(Duration::from_secs(30)))
        .unwrap_or_default();
    if !target.is_zero() {
        player.command(Command::Seek(target));
    }
    player.command(Command::Play);
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut fallback = None;
    loop {
        ensure!(!cancelled(), "Poster request cancelled");
        if let Some(frame) = player.poll()?.frame {
            if frame.pts + Duration::from_millis(50) >= target {
                return Ok(frame);
            }
            fallback = Some(frame);
        }
        if Instant::now() >= deadline
            || matches!(player.status().state, State::Ended | State::Failed)
        {
            return fallback.ok_or_else(|| anyhow::anyhow!("No video frame available"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Status, Update};
    use std::cell::Cell;

    struct Fake {
        duration: u64,
        seek: Cell<Option<Duration>>,
    }
    impl Playback for Fake {
        fn command(&self, cmd: Command) {
            if let Command::Seek(t) = cmd {
                assert!(self.seek.replace(Some(t)).is_none());
            }
        }
        fn status(&self) -> Status {
            Status {
                seekable: true,
                duration: Some(Duration::from_millis(self.duration)),
                ..Default::default()
            }
        }
        fn poll(&mut self) -> Result<Update> {
            Ok(Update {
                frame: Some(Frame {
                    width: 1,
                    height: 1,
                    bgra: [0; 4].into(),
                    pts: self.seek.get().unwrap_or_default(),
                }),
                ..Default::default()
            })
        }
    }
    #[test]
    fn position_and_short_clips() {
        for (duration, target) in [(250, None), (12000, Some(1200)), (600000, Some(30000))] {
            let mut fake = Fake {
                duration,
                seek: Cell::new(None),
            };
            extract(&mut fake, || false).unwrap();
            assert_eq!(fake.seek.get(), target.map(Duration::from_millis));
        }
    }
    #[test]
    #[ignore = "Set PICHOUSE_POSTER_CLIP to a local video"]
    fn local_poster() {
        let file = std::env::var_os("PICHOUSE_POSTER_CLIP").unwrap();
        let f = poster(Path::new(&file), || false).unwrap();
        eprintln!("{} x {} at {:?}", f.width, f.height, f.pts);
        assert_eq!(f.bgra.len(), (f.width * f.height * 4) as usize);
    }
}
