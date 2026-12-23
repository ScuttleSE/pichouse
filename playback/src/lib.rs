//! Playback interface for local video. The client owns the window and rendering.
use anyhow::Result;
mod extract;
pub mod verify;
pub use extract::frame_at;
#[cfg(any(feature = "alhazen", feature = "test-backend"))]
pub use extract::selected_frame;
mod metadata;
pub use metadata::{probe, VideoMetadata};
pub mod stashphash;
use std::{sync::Arc, time::Duration};

pub fn legacy_extension(ext: &str) -> bool {
    ["avi", "wmv", "mpg", "mpeg", "flv"]
        .iter()
        .any(|s| ext.eq_ignore_ascii_case(s))
}

#[cfg(feature = "alhazen")]
mod alhazen;
#[cfg(feature = "alhazen")]
pub use alhazen::{open, ENGINE, LICENSES};
#[cfg(all(feature = "test-backend", not(feature = "alhazen")))]
mod substitute;
#[cfg(all(feature = "test-backend", not(feature = "alhazen")))]
pub use substitute::{open, ENGINE, LICENSES};
#[cfg(any(feature = "alhazen", feature = "test-backend"))]
mod poster;
#[cfg(any(feature = "alhazen", feature = "test-backend"))]
pub use poster::poster;

#[derive(Default, Clone, Copy)]
pub struct Config {
    pub software_only: bool,
    pub disable_external_decoders: bool,
    pub disable_audio: bool,
    pub max_output_size: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Loading,
    Buffering,
    Playing,
    Paused,
    Ended,
    Failed,
}

pub enum Command {
    Play,
    Pause,
    Seek(Duration),
    Volume(f32),
    Mute(bool),
    Speed(f64),
    MaxOutputSize(Option<(u32, u32)>),
}

#[derive(Default)]
pub struct Status {
    pub state: State,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub seekable: bool,
    pub source_size: Option<(u32, u32)>,
    pub audio_active: bool,
    pub volume: f32,
    pub muted: bool,
    pub speed: f64,
    pub decoder: Option<&'static str>,
    pub conversion: &'static str,
    pub transfer: String,
    pub dropped: u64,
}

/// Each row has `width * 4` BGRA bytes. The client can retain a frame after a seek.
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
    pub pts: Duration,
}

impl Frame {
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[derive(Default)]
pub struct Update {
    pub frame: Option<Frame>,
    pub warnings: Vec<String>,
}

/// Open and release the player on a worker thread.
/// Playback, buffering and audio synchronization belong to the implementation.
pub trait Playback: Send {
    fn command(&self, command: Command);
    fn status(&self) -> Status;
    /// Return a new frame only when due. Never wait for decoding on the UI thread.
    fn poll(&mut self) -> Result<Update>;
}
