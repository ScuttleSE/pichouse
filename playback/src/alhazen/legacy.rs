//! FFmpeg reads the file and decodes packets. Alhazen owns the queues, audio clock and seek generations.
use super::{Alhazen, Config, Playback};
use alhazen_core::{
    backend::{Backend, Registry},
    color::Transfer,
    decode::{AudioBuffer, AudioDecoder, DecodedFrame, VideoDecoder},
    demux::{Codec, ContainerFormat, Demuxer, Packet, StreamInfo, StreamKind},
    source::MediaSource,
    Error, OutputPrefs, Player, Result,
};
use std::{
    ffi::{c_char, c_void, CStr, CString},
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

#[repr(C)]
#[derive(Default)]
struct Info {
    duration: i64,
    width: i32,
    height: i32,
    rate: i32,
    seekable: i32,
}

#[repr(C)]
#[derive(Default)]
struct Encoded {
    pts: i64,
    dts: i64,
    data: *const u8,
    size: i32,
    key: i32,
    audio: i32,
}

#[repr(C)]
#[derive(Default)]
struct Picture {
    pts: i64,
    width: i32,
    height: i32,
    samples: i32,
    rate: i32,
    hardware: i32,
}

type Handle = *mut c_void;
unsafe extern "C" {
    fn ph_load() -> *const c_char;
    #[cfg(test)]
    fn ph_major() -> i32;
    fn ph_open(
        path: *const c_char,
        formats: *const c_char,
        audio: i32,
        info: *mut Info,
        cancelled: extern "C" fn(*const c_void) -> i32,
        token: *const c_void,
    ) -> Handle;
    fn ph_close(input: Handle);
    fn ph_read(input: Handle, packet: *mut Encoded) -> i32;
    fn ph_seek(input: Handle, target: i64) -> i32;
    fn ph_decoder(input: Handle, audio: i32, hardware: i32) -> Handle;
    fn ph_free(decoder: Handle);
    fn ph_flush(decoder: Handle);
    fn ph_send(decoder: Handle, data: *const u8, size: i32, key: i32, pts: i64, dts: i64) -> i32;
    fn ph_receive(decoder: Handle, picture: *mut Picture) -> i32;
    fn ph_bgra(decoder: Handle, pixels: *mut u8, width: i32, height: i32) -> i32;
    fn ph_audio(decoder: Handle, samples: *mut f32) -> i32;
}

#[derive(Default)]
pub(super) struct Control {
    stop: AtomicBool,
    vaapi: AtomicBool,
}

impl Control {
    pub(super) fn cancel(&self) {
        self.stop.store(true, Relaxed)
    }
    pub(super) fn decoder(&self) -> &'static str {
        if self.vaapi.load(Relaxed) {
            "ffmpeg-vaapi"
        } else {
            "ffmpeg-cpu"
        }
    }
}

extern "C" fn cancelled(token: *const c_void) -> i32 {
    // Input holds this Arc until ph_close returns.
    unsafe { (*token.cast::<Control>()).stop.load(Relaxed) as i32 }
}

struct Input {
    handle: Handle,
    streams: Vec<StreamInfo>,
    control: Arc<Control>,
}

struct Decoder {
    handle: Handle,
    limit: Option<(u32, u32)>,
    control: Arc<Control>,
}

// Each worker owns one independent FFmpeg context. No two workers use the same handle.
unsafe impl Send for Input {}
unsafe impl Send for Decoder {}
impl Drop for Input {
    fn drop(&mut self) {
        unsafe { ph_close(self.handle) }
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ph_free(self.handle) }
    }
}

fn time(us: i64) -> Duration {
    Duration::from_micros(us.max(0) as u64)
}

impl Demuxer for Input {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn seek(&mut self, target: Duration) -> Result<Duration> {
        let us = target.as_micros().min(i64::MAX as u128) as i64;
        let rc = unsafe { ph_seek(self.handle, us) };
        if rc < 0 {
            return Err(Error::Seek(format!("FFmpeg seek: {rc}")));
        }
        Ok(target)
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        let mut p = Encoded::default();
        let rc = unsafe { ph_read(self.handle, &mut p) };
        if rc < 0 {
            return Err(Error::Demux(format!("FFmpeg read: {rc}")));
        }
        if rc == 0 {
            return Ok(None);
        }
        // Keep signed decode and presentation times for reordered frames and preroll.
        let mut data = Vec::with_capacity(16 + p.size as usize);
        data.extend_from_slice(&p.pts.to_ne_bytes());
        data.extend_from_slice(&p.dts.to_ne_bytes());
        // The packet remains valid until the next read on this input.
        data.extend_from_slice(unsafe { std::slice::from_raw_parts(p.data, p.size as usize) });
        Ok(Some(Packet {
            stream: p.audio as u32,
            pts: time(if p.pts == i64::MIN { p.dts } else { p.pts }),
            keyframe: p.key != 0,
            data,
            generation: 0,
        }))
    }
}

impl Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let data = &packet.data;
        if data.len() <= 16 {
            return Err(Error::Decode("Empty FFmpeg packet".into()));
        }
        let pts = i64::from_ne_bytes(data[..8].try_into().unwrap());
        let dts = i64::from_ne_bytes(data[8..16].try_into().unwrap());
        let payload = &data[16..];
        let rc = unsafe {
            ph_send(
                self.handle,
                payload.as_ptr(),
                payload.len() as i32,
                packet.keyframe as i32,
                pts,
                dts,
            )
        };
        if rc < 0 {
            return Err(Error::Decode(format!("FFmpeg packet: {rc}")));
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Picture>> {
        let mut picture = Picture::default();
        let rc = unsafe { ph_receive(self.handle, &mut picture) };
        if rc < 0 {
            return Err(Error::Decode(format!("FFmpeg frame: {rc}")));
        }
        Ok((rc != 0).then_some(picture))
    }

    fn drain(&mut self) {
        unsafe {
            ph_send(self.handle, std::ptr::null(), 0, 0, 0, 0);
        }
    }
}

impl VideoDecoder for Decoder {
    fn send_packet(&mut self, p: &Packet) -> Result<()> {
        self.send(p)
    }
    fn send_eof(&mut self) {
        self.drain()
    }
    fn flush(&mut self) {
        unsafe { ph_flush(self.handle) }
    }
    fn set_output_hint(&mut self, limit: Option<(u32, u32)>) {
        self.limit = limit
    }
    fn receive_frame(&mut self) -> Result<Option<DecodedFrame>> {
        let Some(f) = self.receive()? else {
            return Ok(None);
        };
        self.control.vaapi.store(f.hardware != 0, Relaxed);
        let source = (f.width as u32, f.height as u32);
        let (width, height) = self
            .limit
            .and_then(|limit| alhazen_core::scale::fit_within(source.0, source.1, limit))
            .unwrap_or(source);
        // Leave space for SIMD stores at the end of the last row.
        let len = width as usize * height as usize * 4;
        let mut pixels = vec![0; len + 64];
        let rows = unsafe {
            ph_bgra(
                self.handle,
                pixels.as_mut_ptr(),
                width as i32,
                height as i32,
            )
        };
        if rows != height as i32 {
            return Err(Error::Decode("FFmpeg pixel conversion failed".into()));
        }
        pixels.truncate(len);
        Ok(Some(DecodedFrame::Bgra {
            width,
            height,
            bgra: pixels.into(),
            transfer: Transfer::Sdr,
            pts: time(f.pts),
        }))
    }
}

impl AudioDecoder for Decoder {
    fn send_packet(&mut self, p: &Packet) -> Result<()> {
        self.send(p)
    }
    fn send_eof(&mut self) {
        self.drain()
    }
    fn flush(&mut self) {
        unsafe { ph_flush(self.handle) }
    }
    fn receive_samples(&mut self) -> Result<Option<AudioBuffer>> {
        let Some(f) = self.receive()? else {
            return Ok(None);
        };
        let mut samples = vec![0.0; f.samples as usize * 2];
        let frames = unsafe { ph_audio(self.handle, samples.as_mut_ptr()) };
        if frames < 0 {
            return Err(Error::Decode(format!("FFmpeg audio: {frames}")));
        }
        samples.truncate(frames as usize * 2);
        Ok(Some(AudioBuffer {
            samples,
            rate: f.rate as u32,
            channels: 2,
            pts: time(f.pts),
        }))
    }
}

// Transfer each decoder to its worker before the demux thread starts.
struct Codecs {
    video: Mutex<Option<Decoder>>,
    audio: Mutex<Option<Decoder>>,
}

impl Backend for Codecs {
    fn name(&self) -> &'static str {
        "ffmpeg-libraries"
    }
    fn priority(&self) -> i32 {
        0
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
    fn supports_video(&self, s: &StreamInfo) -> bool {
        s.kind == StreamKind::Video
    }
    fn supports_audio(&self, s: &StreamInfo) -> bool {
        s.kind == StreamKind::Audio
    }
    fn open_video_decoder(
        &self,
        _: &StreamInfo,
        _: usize,
        _: OutputPrefs,
    ) -> Result<Box<dyn VideoDecoder>> {
        Ok(Box::new(
            self.video
                .lock()
                .unwrap()
                .take()
                .ok_or(Error::Unsupported("video codec"))?,
        ))
    }
    fn open_audio_decoder(&self, _: &StreamInfo) -> Result<Box<dyn AudioDecoder>> {
        Ok(Box::new(
            self.audio
                .lock()
                .unwrap()
                .take()
                .ok_or(Error::Unsupported("audio codec"))?,
        ))
    }
}

fn prepare(path: &Path, options: Config) -> anyhow::Result<(Input, Codecs, bool)> {
    static LOAD: OnceLock<Option<String>> = OnceLock::new();
    if let Some(name) = LOAD.get_or_init(|| unsafe {
        let missing = ph_load();
        (!missing.is_null()).then(|| CStr::from_ptr(missing).to_string_lossy().into_owned())
    }) {
        anyhow::bail!("Missing FFmpeg library or function: {name}");
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let formats = CString::new(crate::metadata::LOCAL_FORMATS)?;
    let mut info = Info::default();
    let control = Arc::new(Control::default());
    let handle = unsafe {
        ph_open(
            path.as_ptr(),
            formats.as_ptr(),
            (!options.disable_audio) as i32,
            &mut info,
            cancelled,
            Arc::as_ptr(&control).cast(),
        )
    };
    anyhow::ensure!(!handle.is_null(), "FFmpeg cannot read this video container");
    let mut video = StreamInfo::new(0, StreamKind::Video, Codec::Other("FFmpeg video".into()));
    video.width = info.width as u32;
    video.height = info.height as u32;
    video.duration = (info.duration > 0).then(|| time(info.duration));
    let mut input = Input {
        handle,
        streams: vec![video],
        control: control.clone(),
    };
    if info.rate > 0 {
        let mut audio = StreamInfo::new(1, StreamKind::Audio, Codec::Other("FFmpeg audio".into()));
        audio.sample_rate = info.rate as u32;
        audio.channels = 2;
        input.streams.push(audio);
    }
    let decoder = |audio: bool, hardware: bool| {
        let handle = unsafe { ph_decoder(handle, audio as i32, hardware as i32) };
        (!handle.is_null()).then(|| Decoder {
            handle,
            control: control.clone(),
            limit: options.max_output_size,
        })
    };
    let video = decoder(false, !options.software_only).or_else(|| {
        if options.software_only {
            None
        } else {
            decoder(false, false)
        }
    });
    anyhow::ensure!(video.is_some(), "FFmpeg cannot decode this video stream");
    let audio = if info.rate > 0 {
        decoder(true, false)
    } else {
        None
    };
    Ok((
        input,
        Codecs {
            video: Mutex::new(video),
            audio: Mutex::new(audio),
        },
        info.seekable != 0,
    ))
}

pub(super) fn open(path: &Path, options: Config) -> anyhow::Result<Box<dyn Playback>> {
    open_config(path, options, super::config(options))
}

pub(super) fn open_config(
    path: &Path,
    options: Config,
    mut config: alhazen_core::PlayerConfig,
) -> anyhow::Result<Box<dyn Playback>> {
    let (input, codecs, seekable) = prepare(path, options)?;
    let control = input.control.clone();
    let mut registry = Registry::empty();
    registry.register(Arc::new(codecs));
    config.registry = Some(Arc::new(registry));
    let player = Player::open_with_demuxer(Box::new(input), seekable, config)?;
    Ok(Box::new(Alhazen {
        player,
        legacy: Some(control),
        warning: None,
        last: None,
    }))
}

#[test]
#[ignore = "Gitea generates the legacy samples"]
fn legacy_playback() {
    check_playback(&[
        "clip.avi",
        "mjpeg.avi",
        "clip.wmv",
        "clip.mpg",
        "clip.mpeg",
        "clip.flv",
        "avc.flv",
    ]);
}

#[test]
#[ignore = "Gitea selects the FFmpeg libraries for each process"]
fn adapter_playback() {
    check_playback(&["clip.m4v"]);
    let expected: i32 = std::env::var("PICHOUSE_EXPECT_FORMAT")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(unsafe { ph_major() }, expected);
}

#[cfg(test)]
fn check_playback(names: &[&str]) {
    use crate::Command;
    use alhazen_core::audio::{AudioOutputConfig, NullOutput};
    use std::time::Instant;
    let dir = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
    for &name in names {
        eprintln!("Audio and controls: {name}");
        let options = Config {
            software_only: true,
            ..Default::default()
        };
        let device = NullOutput::new(48000, 2);
        let mut config = super::config(options);
        config.audio_output = AudioOutputConfig::Null(device.clone());
        let start = Instant::now();
        let mut player = open_config(&dir.join(name), options, config).unwrap();
        assert!(player.status().audio_active);
        assert_eq!(player.status().decoder, Some("ffmpeg-cpu"));
        player.command(Command::Volume(0.5));
        player.command(Command::Play);
        for second in [0, 3, 1] {
            let target = Duration::from_secs(second);
            let at = Instant::now();
            if second != 0 {
                player.command(Command::Seek(target));
            }
            let mut heard = false;
            let mut frames = 0;
            while !heard || frames < 5 {
                assert!(
                    at.elapsed() < Duration::from_secs(8),
                    "{name}: {second} s, audio {heard}, frames {frames}"
                );
                if let Some(frame) = player.poll().unwrap().frame {
                    if frame.pts >= target && frame.pts < target + Duration::from_secs(1) {
                        assert!(
                            player.status().position.abs_diff(frame.pts)
                                < Duration::from_millis(250)
                        );
                        frames += 1;
                    }
                }
                heard |= device.pull(480).iter().any(|v| v.abs() > 0.001);
                std::thread::sleep(Duration::from_millis(10));
            }
            player.command(Command::Pause);
            assert!(device.pull(480).iter().all(|v| *v == 0.0));
            player.command(Command::Play);
        }
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let rss = status.lines().find(|s| s.starts_with("VmRSS:")).unwrap();
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let ticks: u64 = stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .skip(11)
            .take(2)
            .map(|value| value.parse::<u64>().unwrap())
            .sum();
        eprintln!(
            "{name}: {:?}, {rss}, cumulative CPU ticks {ticks}",
            start.elapsed()
        );
    }
    let invalid = dir.join("invalid.avi");
    std::fs::write(&invalid, b"invalid").unwrap();
    assert!(open(&invalid, Config::default()).is_err());
    std::fs::remove_file(invalid).unwrap();
}
