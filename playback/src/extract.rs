use crate::{Command, Frame, Playback, State};
use anyhow::{ensure, Result};
use std::time::{Duration, Instant};

/// Read the selected frame on a separate player. Reject a different presentation time.
#[cfg(any(feature = "alhazen", feature = "test-backend"))]
pub fn selected_frame(
    path: &std::path::Path,
    target: Duration,
    size: Option<(u32, u32)>,
    cancelled: impl Fn() -> bool,
) -> Result<Frame> {
    let mut player = crate::open(
        path.to_owned(),
        crate::Config {
            disable_audio: true,
            max_output_size: size,
            ..Default::default()
        },
    )?;
    let source = player.status().source_size;
    let deadline = Instant::now() + Duration::from_secs(12);
    player.command(Command::Pause);
    player.command(Command::Seek(target));
    loop {
        ensure!(!cancelled(), "Frame request cancelled");
        if let Some(frame) = player.poll()?.frame {
            // The file time base can round a seek to the nearest millisecond.
            if frame.pts.abs_diff(target) <= Duration::from_millis(1) {
                ensure!(
                    size.is_some() || source.is_none_or(|s| s == frame.size()),
                    "The decoder reduced the frame size"
                );
                return Ok(frame);
            }
            ensure!(frame.pts < target, "The decoder skipped the selected frame");
            player.command(Command::Play);
        }
        ensure!(
            Instant::now() < deadline
                && !matches!(player.status().state, State::Ended | State::Failed),
            "Cannot decode the selected frame"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
}

/// Seek a separate silent player. Return the approximate frame with its actual timestamp.
pub fn frame_at(
    player: &mut dyn Playback,
    target: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<Frame> {
    ensure!(!cancelled(), "Preview cancelled");
    player.command(Command::Seek(target));
    let result = read_frame(player, target, false, cancelled);
    player.command(Command::Pause);
    result
}

pub(crate) fn read_frame(
    player: &mut dyn Playback,
    target: Duration,
    poster: bool,
    cancelled: impl Fn() -> bool,
) -> Result<Frame> {
    player.command(Command::Play);
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut fallback = None;
    loop {
        ensure!(!cancelled(), "Frame request cancelled");
        if let Some(frame) = player.poll()?.frame {
            ensure!(!cancelled(), "Frame request cancelled");
            // A previous seek can still have a frame when the player receives a new target.
            if frame.pts + Duration::from_millis(50) >= target
                && (poster || frame.pts <= target + Duration::from_millis(500))
            {
                return Ok(frame);
            }
            if poster {
                fallback = Some(frame);
            }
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

    #[test]
    #[cfg(feature = "alhazen")]
    #[ignore = "Set PICHOUSE_VIEWER_CLIP to an eight second clip"]
    fn selected_source_frame() {
        let path = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIEWER_CLIP").unwrap());
        let mut player = crate::open(
            path.clone(),
            crate::Config {
                disable_audio: true,
                ..Default::default()
            },
        )
        .unwrap();
        player.command(Command::Play);
        let start = Instant::now();
        let mut frames = Vec::new();
        while frames.len() < 40 {
            assert!(start.elapsed() < Duration::from_secs(6));
            if let Some(frame) = player.poll().unwrap().frame {
                frames.push(frame);
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        drop(player);
        for index in [0, 7, 39] {
            let expected = &frames[index];
            let actual = selected_frame(&path, expected.pts, None, || false).unwrap();
            eprintln!("{} {:?} {:?}", index, expected.pts, actual.pts);
            assert_eq!(actual.size(), expected.size());
            assert!(
                expected.bgra == actual.bgra,
                "Wrong pixels at {:?}",
                expected.pts
            );
        }
    }

    #[derive(Default)]
    struct Player {
        playing: Cell<bool>,
        target: Cell<Option<Duration>>,
        polls: u32,
    }

    impl Playback for Player {
        fn command(&self, command: Command) {
            match command {
                Command::Play => self.playing.set(true),
                Command::Pause => self.playing.set(false),
                Command::Seek(t) => self.target.set(Some(t)),
                _ => panic!("Unexpected command"),
            }
        }

        fn status(&self) -> Status {
            Status::default()
        }

        fn poll(&mut self) -> Result<Update> {
            self.polls += 1;
            let pts = if self.polls == 1 {
                Duration::from_secs(30)
            } else {
                self.target.get().unwrap() + Duration::from_millis(20)
            };
            Ok(Update {
                frame: Some(Frame {
                    width: 1,
                    height: 1,
                    bgra: [0; 4].into(),
                    pts,
                }),
                ..Default::default()
            })
        }
    }

    #[test]
    fn reject_old_frame_and_pause_after_seek() {
        let mut player = Player::default();
        let frame = frame_at(&mut player, Duration::ZERO, || false).unwrap();
        assert_eq!(frame.pts, Duration::from_millis(20));
        assert_eq!(player.polls, 2);
        assert!(!player.playing.get());
    }

    #[test]
    fn cancel_before_seek_and_during_poll() {
        let mut player = Player::default();
        assert!(frame_at(&mut player, Duration::ZERO, || true).is_err());
        assert_eq!(player.target.get(), None);
        let checks = Cell::new(0);
        assert!(frame_at(&mut player, Duration::ZERO, || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        })
        .is_err());
        assert_eq!(player.polls, 1);
        assert!(!player.playing.get());
    }
}
