mod va;
use crate::{Decoder, Mode, Picture};
use anyhow::{bail, ensure, Context, Result};
use oxideav_core::{self as av, MediaType, PixelFormat::*};
use std::{fs::File, io::BufReader, path::Path};

struct Movie {
    ctx: av::RuntimeContext,
    input: Box<dyn av::Demuxer>,
    track: av::StreamInfo,
    video: Video,
    audio: Option<(u32, Box<dyn av::Decoder>)>,
    audio_report: String,
    audio_frames: usize,
    duration: f64,
    drained: bool,
    target: Option<f64>,
}

enum Video {
    Cpu(Box<dyn av::Decoder>),
    Gpu(Box<va::Gpu>),
}

struct Decoded {
    frame: av::VideoFrame,
    size: [usize; 2],
    format: av::PixelFormat,
}

impl Video {
    fn receive(&mut self, track: &av::StreamInfo, drained: bool) -> Result<Option<Decoded>> {
        match self {
            Self::Gpu(gpu) => Ok(gpu.receive(drained)),
            Self::Cpu(cpu) => loop {
                match cpu.receive_frame() {
                    Ok(av::Frame::Video(frame)) => {
                        let p = cpu.output_params().unwrap_or_else(|| track.params.clone());
                        let size = [
                            p.width.or(track.params.width).context("Missing width")? as usize,
                            p.height.or(track.params.height).context("Missing height")? as usize,
                        ];
                        let format = cpu
                            .output_pixel_format()
                            .or(p.pixel_format)
                            .unwrap_or(Yuv420P);
                        return Ok(Some(Decoded {
                            frame,
                            size,
                            format,
                        }));
                    }
                    Ok(_) => continue,
                    Err(av::Error::NeedMore | av::Error::Eof) => return Ok(None),
                    Err(e) => return Err(e.into()),
                }
            },
        }
    }
}

fn video_decoder(ctx: &av::RuntimeContext, track: &av::StreamInfo, mode: Mode) -> Result<Video> {
    if mode == Mode::Hardware {
        return Ok(Video::Gpu(Box::new(
            va::Gpu::open(&track.params)
                .context("VA-API failed. Use --software for CPU decoding")?,
        )));
    }
    let mut decoder = ctx
        .codecs
        .first_decoder(&track.params)
        .with_context(|| format!("Cannot decode {}", track.params.codec_id))?;
    decoder.set_execution_context(&av::ExecutionContext::auto());
    Ok(Video::Cpu(decoder))
}

pub fn open(path: &Path, mode: Mode) -> Result<Box<dyn Decoder>> {
    let mut ctx = av::RuntimeContext::new();
    oxideav_mp4::register(&mut ctx);
    oxideav_mkv::register(&mut ctx);
    oxideav_h264::register(&mut ctx);
    oxideav_h265::register(&mut ctx);
    oxideav_aac::register(&mut ctx);
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let format = ctx
        .containers
        .container_for_extension(&ext)
        .context("Use MP4 or MKV")?;
    let input = ctx.containers.open_demuxer(
        format,
        Box::new(BufReader::new(File::open(path)?)),
        &ctx.codecs,
    )?;
    let find = |kind| {
        input
            .streams()
            .iter()
            .find(|s| s.params.media_type == kind)
            .cloned()
    };
    let track = find(MediaType::Video).context("No video track")?;
    ensure!(track.time_base.is_valid(), "Invalid video time base");
    let duration = track
        .duration
        .map(|d| track.time_base.seconds_of(d))
        .filter(|d| *d > 0.)
        .or_else(|| input.duration_micros().map(|d| d as f64 / 1e6))
        .unwrap_or_default()
        .max(0.);
    let video = video_decoder(&ctx, &track, mode)?;
    let mut audio_report = "none".to_string();
    let audio = find(MediaType::Audio).and_then(|s| {
        audio_report = format!(
            "{} {} Hz",
            s.params.codec_id,
            s.params.sample_rate.unwrap_or_default()
        );
        match ctx.codecs.first_decoder(&s.params) {
            Ok(a) => Some((s.index, a)),
            Err(e) => {
                audio_report.push_str(&format!(" (unavailable: {e})"));
                None
            }
        }
    });
    Ok(Box::new(Movie {
        ctx,
        input,
        track,
        video,
        audio,
        audio_report,
        audio_frames: 0,
        duration,
        drained: false,
        target: None,
    }))
}

impl Movie {
    fn audio_packet(&mut self, packet: Option<&av::Packet>) -> Result<()> {
        let Some((_, a)) = &mut self.audio else {
            return Ok(());
        };
        match packet {
            Some(p) => a.send_packet(p)?,
            None => a.flush()?,
        }
        loop {
            match a.receive_frame() {
                Ok(av::Frame::Audio(_)) => self.audio_frames += 1,
                Ok(_) => (),
                Err(av::Error::NeedMore | av::Error::Eof) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
        }
    }
    fn check_audio(&mut self, packet: Option<&av::Packet>) {
        if let Err(e) = self.audio_packet(packet) {
            self.audio_report.push_str(&format!(" (decode error: {e})"));
            self.audio = None;
        }
    }
}

impl Decoder for Movie {
    fn duration(&self) -> f64 {
        self.duration
    }
    fn summary(&self) -> String {
        let p = &self.track.params;
        let fps = p
            .frame_rate
            .map(|r| format!("{:.2} fps", r.as_f64()))
            .unwrap_or_else(|| "unknown fps".into());
        let decoder = match &self.video {
            Video::Cpu(_) => Mode::Software.label(),
            Video::Gpu(g) => &g.label,
        };
        format!(
            "{decoder}\n{} · {} · {}×{} · {} · {:.3} s\nAudio: {} · {} frames decoded (silent)",
            self.input.format_name(),
            p.codec_id,
            p.width.unwrap_or_default(),
            p.height.unwrap_or_default(),
            fps,
            self.duration,
            self.audio_report,
            self.audio_frames
        )
    }
    fn seek(&mut self, at: f64) -> Result<()> {
        let pts = self.track.time_base.ticks_of(at) + self.track.start_time.unwrap_or(0);
        self.input.seek_to(self.track.index, pts)?;
        let mode = match self.video {
            Video::Cpu(_) => Mode::Software,
            Video::Gpu(_) => Mode::Hardware,
        };
        self.video = video_decoder(&self.ctx, &self.track, mode)?;
        if let Some((idx, a)) = &mut self.audio {
            let stream = self
                .input
                .streams()
                .iter()
                .find(|s| s.index == *idx)
                .context("Missing audio track")?;
            *a = self.ctx.codecs.first_decoder(&stream.params)?;
        }
        self.drained = false;
        self.target = Some(at);
        Ok(())
    }
    fn next(&mut self, render: bool, cancelled: &dyn Fn() -> bool) -> Result<Option<Picture>> {
        let mut fallback = None;
        let target = self.target.take();
        while !cancelled() {
            match self.video.receive(&self.track, self.drained)? {
                Some(Decoded {
                    frame: v,
                    size,
                    format: fmt,
                }) => {
                    let pts = v.pts.context("Missing video timestamp")?;
                    let at = self
                        .track
                        .time_base
                        .seconds_of(pts - self.track.start_time.unwrap_or(0));
                    if target.is_some_and(|t| at + 0.000_001 < t) {
                        fallback = Some((at, size, v, fmt));
                        continue;
                    }
                    let rgb = if render {
                        rgb(&v, size, fmt)?
                    } else {
                        Vec::new()
                    };
                    return Ok(Some(Picture { at, size, rgb }));
                }
                None if self.drained => {
                    if let Some((at, size, v, fmt)) = fallback {
                        return Ok(Some(Picture {
                            at,
                            size,
                            rgb: rgb(&v, size, fmt)?,
                        }));
                    }
                    return Ok(None);
                }
                None => (),
            }
            match self.input.next_packet() {
                Ok(p) if p.stream_index == self.track.index => match &mut self.video {
                    Video::Cpu(cpu) => cpu.send_packet(&p)?,
                    Video::Gpu(gpu) => gpu.send(&p).context("VA-API decode failed")?,
                },
                Ok(p)
                    if self
                        .audio
                        .as_ref()
                        .is_some_and(|(i, _)| *i == p.stream_index) =>
                {
                    self.check_audio(Some(&p))
                }
                Ok(_) => (),
                Err(av::Error::Eof) => {
                    if let Video::Cpu(cpu) = &mut self.video {
                        cpu.flush()?;
                    }
                    self.check_audio(None);
                    self.drained = true;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }
}

// Use limited-range BT.709 for the preview. Do not use it for color evaluation.
fn rgb(v: &av::VideoFrame, [w, h]: [usize; 2], fmt: av::PixelFormat) -> Result<Vec<u8>> {
    let (sx, sy, bits) = match fmt {
        Yuv420P | YuvJ420P => (1, 1, 8),
        Yuv422P => (1, 0, 8),
        Yuv444P => (0, 0, 8),
        Yuv420P10Le => (1, 1, 10),
        Yuv422P10Le => (1, 0, 10),
        Yuv444P10Le => (0, 0, 10),
        Yuv420P12Le => (1, 1, 12),
        Yuv422P12Le => (1, 0, 12),
        Yuv444P12Le => (0, 0, 12),
        _ => bail!("Unsupported preview format: {fmt:?}"),
    };
    ensure!(
        w > 0 && h > 0 && w <= 16384 && h <= 16384 && v.planes.len() >= 3,
        "Invalid frame dimensions or planes"
    );
    let bytes = if bits == 8 { 1 } else { 2 };
    for (i, p) in v.planes[..3].iter().enumerate() {
        let (pw, ph) = if i == 0 {
            (w, h)
        } else {
            (w.div_ceil(1 << sx), h.div_ceil(1 << sy))
        };
        ensure!(
            p.stride >= pw * bytes && p.data.len() / p.stride >= ph,
            "Invalid plane {i}"
        );
    }
    let sample = |i: usize, x: usize, y: usize| {
        let p = &v.planes[i];
        let k = y * p.stride + x * bytes;
        if bits == 8 {
            p.data[k] as i32
        } else {
            (u16::from_le_bytes([p.data[k], p.data[k + 1]]) >> (bits - 8)) as i32
        }
    };
    let clip = |n: i32| ((n + 128) >> 8).clamp(0, 255) as u8;
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let l = 298 * (sample(0, x, y) - 16);
            let u = sample(1, x >> sx, y >> sy) - 128;
            let r = sample(2, x >> sx, y >> sy) - 128;
            out.extend_from_slice(&[
                clip(l + 459 * r),
                clip(l - 55 * u - 136 * r),
                clip(l + 541 * u),
            ]);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_respects_stride_and_rejects_short_planes() {
        let plane = |stride, data| av::VideoPlane { stride, data };
        let mut v = av::VideoFrame {
            pts: Some(0),
            planes: vec![
                plane(2, vec![16, 0, 235, 0]),
                plane(1, vec![128]),
                plane(1, vec![128]),
            ],
        };
        assert_eq!(rgb(&v, [1, 2], Yuv420P).unwrap(), [0, 0, 0, 255, 255, 255]);
        v.planes[0].data.clear();
        assert!(rgb(&v, [1, 2], Yuv420P).is_err());
    }
}
