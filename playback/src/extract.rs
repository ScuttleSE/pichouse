use crate::{Command, Frame, Playback, State};
use anyhow::{ensure, Result};
use std::time::{Duration, Instant};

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
