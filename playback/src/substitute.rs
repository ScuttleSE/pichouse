//! A deterministic player for integration tests. It does not decode media.
use crate::{Command, Config, Frame, Playback, State, Status, Update};
use anyhow::Result;
use std::{cell::Cell, path::PathBuf, time::Duration};

pub const ENGINE: &str = "Test player";
pub const LICENSES: &str = "Test player only";
const END: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Substitute {
    position: Cell<Duration>,
    playing: Cell<bool>,
    changed: Cell<bool>,
    muted: Cell<bool>,
    volume: Cell<f32>,
}

pub fn open(path: PathBuf, _: Config) -> Result<Box<dyn Playback>> {
    std::fs::File::open(path)?;
    Ok(Box::new(Substitute::default()))
}

impl Playback for Substitute {
    fn command(&self, command: Command) {
        match command {
            Command::Play => {
                if self.position.get() == END {
                    self.position.set(Duration::ZERO);
                }
                self.playing.set(true);
            }
            Command::Pause => self.playing.set(false),
            Command::Seek(t) => {
                self.position.set(t.min(END));
                self.changed.set(true);
            }
            Command::Volume(v) => self.volume.set(v),
            Command::Mute(m) => self.muted.set(m),
            Command::MaxOutputSize(_) | Command::Speed(_) => (),
        }
    }

    fn status(&self) -> Status {
        Status {
            state: if self.position.get() == END {
                State::Ended
            } else if self.playing.get() {
                State::Playing
            } else {
                State::Paused
            },
            position: self.position.get(),
            duration: Some(END),
            seekable: true,
            volume: self.volume.get(),
            muted: self.muted.get(),
            decoder: Some(ENGINE),
            source_size: Some((2, 1)),
            ..Default::default()
        }
    }

    fn poll(&mut self) -> Result<Update> {
        let changed = self.changed.replace(false);
        if !self.playing.get() && !changed {
            return Ok(Update::default());
        }
        let pts = self.position.get();
        if self.playing.get() {
            let next = (pts + Duration::from_millis(100)).min(END);
            self.position.set(next);
            self.playing.set(next < END);
        }
        Ok(Update {
            frame: Some(Frame {
                width: 2,
                height: 1,
                pts,
                bgra: [0, 0, 255, 255, 0, (pts.as_millis() / 100) as u8, 0, 255].into(),
            }),
            warnings: vec![],
        })
    }
}
