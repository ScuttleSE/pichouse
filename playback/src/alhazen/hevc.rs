//! Alhazen 0.9.1 includes a VA-API HEVC decoder but omits HEVC from its backend selector.

use alhazen_core::{
    backend::{Backend, Registry},
    decode::VideoDecoder,
    demux::{Codec, ContainerFormat, Demuxer, StreamInfo, StreamKind},
    source::MediaSource,
    vaapi::VaapiVideoDecoder,
    Error, OutputPrefs, PlayerConfig, Result,
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct Hevc {
    // The registry discards individual errors when it tries another backend.
    failure: Mutex<Option<String>>,
}

impl Hevc {
    pub fn install(config: &mut PlayerConfig) -> Arc<Self> {
        let adapter = Arc::new(Self::default());
        if config.prefer_hardware {
            let mut registry = Registry::with_options(&config.ffmpeg, true);
            registry.register(adapter.clone());
            config.registry = Some(Arc::new(registry));
        }
        adapter
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap().take()
    }
}

impl Backend for Hevc {
    fn name(&self) -> &'static str {
        "vaapi-hevc"
    }
    fn priority(&self) -> i32 {
        100
    }
    fn supports_container(&self, _: ContainerFormat) -> bool {
        false
    }
    fn open_demuxer(
        &self,
        _: ContainerFormat,
        _: Box<dyn MediaSource>,
    ) -> Result<Box<dyn Demuxer>> {
        Err(Error::UnsupportedContainer)
    }
    fn supports_video(&self, stream: &StreamInfo) -> bool {
        stream.kind == StreamKind::Video && stream.codec == Codec::Hevc
    }
    fn open_video_decoder(
        &self,
        stream: &StreamInfo,
        _: usize,
        prefs: OutputPrefs,
    ) -> Result<Box<dyn VideoDecoder>> {
        // The decoder checks Main and Main 10 support against the driver and sequence headers.
        let decoder = VaapiVideoDecoder::new(stream, prefs).inspect_err(|e| {
            *self.failure.lock().unwrap() = Some(format!("vaapi-hevc: {e}"));
        })?;
        Ok(Box::new(decoder))
    }
}

#[cfg(test)]
mod tests {
    use super::super::config;
    use super::*;
    use crate::Config;

    #[test]
    fn selects_hevc_before_ffmpeg_only_for_video() {
        let mut cfg = config(Config::default());
        let adapter = Hevc::install(&mut cfg);
        let mut video = StreamInfo::new(1, StreamKind::Video, Codec::Hevc);
        let ordered = cfg.registry.unwrap().ordered(None);
        let names: Vec<_> = ordered.iter().map(|b| b.name()).collect();
        assert!(names.contains(&"ffmpeg-cli"));
        assert_eq!(
            ordered
                .iter()
                .find(|b| b.supports_video(&video))
                .unwrap()
                .name(),
            "vaapi-hevc"
        );
        video.kind = StreamKind::Audio;
        assert!(!adapter.supports_video(&video));
        assert!(!adapter.supports_audio(&video));
        video.kind = StreamKind::Video;
        video.codec = Codec::H264;
        assert!(!adapter.supports_video(&video));
    }

    #[test]
    fn respects_backend_switches() {
        for software in [true, false] {
            let mut cfg = config(Config {
                software_only: software,
                disable_external_decoders: true,
                ..Default::default()
            });
            let adapter = Hevc::install(&mut cfg);
            assert_eq!(cfg.ffmpeg.hwaccel, !software);
            let registry = cfg.registry.unwrap();
            assert_eq!(registry.names().contains(&adapter.name()), !software);
            assert!(!registry.names().contains(&"ffmpeg-cli"));
            if !software
                && !std::path::Path::new("/dev/dri/renderD128").exists()
                && !alhazen_core::vaapi::available()
            {
                let video = StreamInfo::new(1, StreamKind::Video, Codec::Hevc);
                assert!(registry
                    .open_video_decoder_except(&video, 1, OutputPrefs::default(), None, None)
                    .is_err());
                assert!(adapter.failure().unwrap().starts_with("vaapi-hevc:"));
            }
        }
    }
}
