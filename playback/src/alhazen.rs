mod hevc;
mod legacy;

use crate::{Command, Config, Frame, Playback, State, Status, Update};
use alhazen_core::{
    audio::AudioOutputConfig, backend::Registry, ffmpeg::FfmpegCliBackend, Player, PlayerConfig,
    PlayerEvent, PlayerState, Source, VideoFrame,
};
use anyhow::{bail, ensure, Result};
use std::{path::PathBuf, sync::Arc, time::Duration};

pub const ENGINE: &str = "Alhazen 0.9.1";
pub const LICENSES: &str = concat!(include_str!("../NOTICE"), "\n", include_str!("../LICENSE"));

fn config(options: Config) -> PlayerConfig {
    let mut cfg = PlayerConfig {
        max_output_size: options.max_output_size,
        prefer_hardware: !options.software_only,
        ..Default::default()
    };
    cfg.ffmpeg.enabled = !options.disable_external_decoders;
    cfg.ffmpeg.hwaccel = !options.software_only;
    if options.disable_audio {
        cfg.audio_output = AudioOutputConfig::Disabled;
    }
    // A backend preference alone still permits VA-API as a fallback.
    if options.software_only {
        let mut registry = Registry::empty_with_native();
        if cfg.ffmpeg.enabled {
            registry.register(Arc::new(FfmpegCliBackend::new(cfg.ffmpeg.clone())));
        }
        cfg.registry = Some(Arc::new(registry));
    }
    cfg
}

pub fn open(path: PathBuf, options: Config) -> Result<Box<dyn Playback>> {
    if path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(crate::legacy_extension)
    {
        ensure!(
            !options.disable_external_decoders,
            "This container requires FFmpeg libraries"
        );
        return legacy::open(&path, options);
    }
    match open_config(path.clone(), config(options)) {
        Err(error) if retry_container(&error, options) => legacy::open(&path, options)
            .map_err(|retry| anyhow::anyhow!("Alhazen: {error:#}. FFmpeg: {retry:#}")),
        result => result,
    }
}

// Retry only a container rejection during open. Do not reopen a NAS file after an I/O error.
fn retry_container(error: &anyhow::Error, options: Config) -> bool {
    !options.disable_external_decoders
        && matches!(
            error.downcast_ref::<alhazen_core::Error>(),
            Some(alhazen_core::Error::Demux(_) | alhazen_core::Error::UnsupportedContainer)
        )
}

fn open_config(path: PathBuf, mut cfg: PlayerConfig) -> Result<Box<dyn Playback>> {
    let adapter = hevc::Hevc::install(&mut cfg);
    let player = Player::open(Source::File(path), cfg).map_err(|e| {
        let error = anyhow::Error::new(e);
        match adapter.failure() {
            Some(reason) => error.context(reason),
            None => error,
        }
    })?;
    ensure!(player.has_video(), "No video track");
    Ok(Box::new(Alhazen {
        legacy: None,
        player,
        warning: adapter.failure(),
        last: None,
    }))
}

struct Alhazen {
    legacy: Option<Arc<legacy::Control>>,
    player: Player,
    warning: Option<String>,
    last: Option<(Duration, u32, u32)>,
}

impl Drop for Alhazen {
    fn drop(&mut self) {
        if let Some(control) = &self.legacy {
            control.cancel();
        }
    }
}

#[cfg(test)]
mod audio_tests;
#[cfg(test)]
mod fallback_tests;

impl Playback for Alhazen {
    fn command(&self, command: Command) {
        match command {
            Command::Play => self.player.play(),
            Command::Pause => self.player.pause(),
            Command::Seek(position) => self.player.seek(position),
            Command::Volume(volume) => self.player.set_volume(volume),
            Command::Mute(muted) => self.player.set_muted(muted),
            Command::Speed(speed) => self.player.set_speed(speed),
            Command::MaxOutputSize(size) => self.player.set_max_output_size(size),
        }
    }
    fn status(&self) -> Status {
        let stats = self.player.stats();
        Status {
            state: match self.player.state() {
                PlayerState::Loading => State::Loading,
                PlayerState::Buffering => State::Buffering,
                PlayerState::Playing => State::Playing,
                PlayerState::Paused => State::Paused,
                PlayerState::Ended => State::Ended,
                PlayerState::Error(_) => State::Failed,
            },
            position: self.player.position(),
            duration: self.player.duration(),
            seekable: self.player.is_seekable(),
            source_size: self.player.video_size(),
            audio_active: self.player.has_audio(),
            volume: self.player.volume(),
            muted: self.player.is_muted(),
            speed: self.player.speed(),
            decoder: self
                .legacy
                .as_ref()
                .map(|c| c.decoder())
                .or(stats.video_backend),
            conversion: if self.legacy.is_some() {
                "swscale"
            } else {
                stats.conversion
            },
            transfer: format!("{:?}", stats.hdr),
            dropped: stats.frames_dropped,
        }
    }
    fn poll(&mut self) -> Result<Update> {
        let mut update = Update::default();
        update.warnings.extend(self.warning.take());
        for event in self.player.events().try_iter() {
            match event {
                PlayerEvent::Error(e) => bail!("{e}"),
                PlayerEvent::Warning(w) => update.warnings.push(w),
                PlayerEvent::FrameReady => self.last = None,
                _ => (),
            }
        }
        if let PlayerState::Error(e) = self.player.state() {
            bail!("{e}");
        }
        if let Some(frame) = self.player.current_frame() {
            let VideoFrame::Bgra {
                width,
                height,
                bgra,
                pts,
            } = frame
            else {
                bail!("Expected BGRA output")
            };
            let key = (pts, width, height);
            if self.last != Some(key) {
                self.last = Some(key);
                update.frame = Some(Frame {
                    width,
                    height,
                    bgra,
                    pts,
                });
            }
        }
        Ok(update)
    }
}
