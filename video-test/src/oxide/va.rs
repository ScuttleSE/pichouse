use super::{av, Decoded};
use crate::{ms, Timing};
use anyhow::{bail, ensure, Context, Result};
use oxideav_vaapi::{
    display::Display,
    h264::H264Decoder,
    hevc::HevcDecoder,
    session::{DecodeError, Planes},
};
use std::time::Instant;
use std::{fs, path::PathBuf};

enum Engine {
    Avc(Box<H264Decoder>),
    Hevc(Box<HevcDecoder>),
}

pub(super) struct Gpu {
    pub label: String,
    engine: Engine,
    length: usize,
    pending: Vec<Decoded>,
}

fn display() -> Result<(Display, String)> {
    let mut nodes: Vec<_> = fs::read_dir("/dev/dri")?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"renderD"))
        .collect();
    nodes.sort_by_key(|e| {
        let vendor = PathBuf::from("/sys/class/drm")
            .join(e.file_name())
            .join("device/vendor");
        (
            !fs::read_to_string(vendor).is_ok_and(|v| v.trim() == "0x1002"),
            e.file_name(),
        )
    });
    ensure!(!nodes.is_empty(), "No render node in /dev/dri");
    let mut errors = Vec::new();
    for entry in nodes {
        let path = entry.path();
        match Display::open_drm(&path) {
            Ok(d) => {
                let driver = d
                    .vendor_string()
                    .unwrap_or_else(|_| "unknown driver".into());
                return Ok((d, format!("VA-API · {} · {driver}", path.display())));
            }
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    bail!("{}", errors.join("; "))
}

// Keep the coded bytes, including emulation prevention bytes, for VA-API.
fn unit<'a>(data: &mut &'a [u8], length: usize) -> Result<&'a [u8]> {
    ensure!((1..=4).contains(&length), "Invalid NAL length size");
    let prefix = data.split_off(..length).context("Missing NAL length")?;
    let n = prefix.iter().fold(0usize, |n, &b| n * 256 + b as usize);
    ensure!(n > 0, "Empty NAL unit");
    data.split_off(..n).context("Truncated NAL unit")
}

fn hevc_config(bytes: &[u8]) -> Result<(usize, Vec<&[u8]>)> {
    ensure!(
        bytes.len() >= 23 && bytes[0] == 1,
        "Expected an HEVC configuration record"
    );
    let mut data = &bytes[23..];
    let mut units = vec![];
    for _ in 0..bytes[22] {
        let header = data.split_off(..3).context("Missing HEVC array header")?;
        for _ in 0..u16::from_be_bytes([header[1], header[2]]) {
            units.push(unit(&mut data, 2)?);
        }
    }
    Ok(((bytes[21] & 3) as usize + 1, units))
}

impl Gpu {
    pub fn open(params: &av::CodecParameters) -> Result<Self> {
        let (display, label) = display()?;
        let (engine, length) = match params.codec_id.to_string().as_str() {
            "h264" | "avc" => {
                let config =
                    oxideav_h264::avcc::AvcDecoderConfigurationRecord::parse(&params.extradata)?;
                let mut decoder = H264Decoder::new(display);
                decoder.decode(config.sps.iter().chain(&config.pps).map(Vec::as_slice))?;
                (Engine::Avc(Box::new(decoder)), config.length_size as usize)
            }
            "h265" | "hevc" => {
                let (length, units) = hevc_config(&params.extradata)?;
                let mut decoder = HevcDecoder::new(display);
                decoder.decode(units)?;
                (Engine::Hevc(Box::new(decoder)), length)
            }
            codec => bail!("Unsupported VA-API codec: {codec}"),
        };
        Ok(Self {
            label,
            engine,
            length,
            pending: Vec::new(),
        })
    }

    pub fn send(&mut self, packet: &av::Packet, timing: &mut Timing) -> Result<()> {
        let start = Instant::now();
        let mut bytes = packet.data.as_slice();
        let mut units = vec![];
        while !bytes.is_empty() {
            units.push(unit(&mut bytes, self.length)?);
        }
        // Each MP4 or MKV video sample contains one access unit. Finish that
        // unit before the next sample so the surface keeps its packet PTS.
        match &mut self.engine {
            Engine::Avc(dec) => {
                let mut pictures = dec.decode(units)?;
                pictures.extend(dec.flush()?);
                timing.decode += ms(start);
                for p in pictures {
                    let t = Instant::now();
                    let before = timing.readback;
                    self.pending
                        .push(read(packet.pts, p.crop, p.bit_depth, |planes| {
                            let copy = Instant::now();
                            dec.read(&p, planes)?;
                            timing.readback += ms(copy);
                            Ok(())
                        })?);
                    timing.layout += ms(t) - (timing.readback - before);
                }
            }
            Engine::Hevc(dec) => {
                let mut pictures = dec.decode(units)?;
                pictures.extend(dec.flush()?);
                timing.decode += ms(start);
                for p in pictures.into_iter().filter(|p| p.output) {
                    let t = Instant::now();
                    let before = timing.readback;
                    self.pending
                        .push(read(packet.pts, p.crop, p.bit_depth, |planes| {
                            let copy = Instant::now();
                            dec.read(&p, planes)?;
                            timing.readback += ms(copy);
                            Ok(())
                        })?);
                    timing.layout += ms(t) - (timing.readback - before);
                }
            }
        }
        Ok(())
    }

    pub fn receive(&mut self, drained: bool) -> Option<Decoded> {
        // VA-API returns decode order. Retain up to 16 pictures for B frames.
        ordered(&mut self.pending, drained)
    }
}

fn ordered(pending: &mut Vec<Decoded>, drained: bool) -> Option<Decoded> {
    if !drained && pending.len() <= 16 {
        return None;
    }
    let (i, _) = pending
        .iter()
        .enumerate()
        .min_by_key(|(_, p)| p.frame.pts)?;
    Some(pending.remove(i))
}

fn read(
    pts: Option<i64>,
    (_, _, width, height): (u32, u32, u32, u32),
    bits: u8,
    copy: impl FnOnce(&mut Planes<'_>) -> Result<(), DecodeError>,
) -> Result<Decoded> {
    let pts = pts.context("Missing VA-API packet timestamp")?;
    let (w, h) = (width as usize, height as usize);
    ensure!(
        w > 0 && h > 0 && w <= 16384 && h <= 16384 && matches!(bits, 8 | 10),
        "Invalid VA-API surface"
    );
    let bytes = if bits == 8 { 1 } else { 2 };
    let cw = w.div_ceil(2);
    let mut y = vec![0; w * h * bytes];
    let mut uv = vec![0; cw * h.div_ceil(2) * bytes * 2];
    copy(&mut Planes::new(&mut y, w * bytes, &mut uv, cw * bytes * 2))?;
    // P010 stores the ten significant bits in the upper bits of each word.
    if bits == 10 {
        for pair in y
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .chain(uv.as_chunks_mut::<2>().0)
        {
            *pair = (u16::from_le_bytes(*pair) >> 6).to_le_bytes();
        }
    }
    let mut u = Vec::with_capacity(uv.len() / 2);
    let mut v = Vec::with_capacity(uv.len() / 2);
    for pair in uv.chunks_exact(2 * bytes) {
        u.extend_from_slice(&pair[..bytes]);
        v.extend_from_slice(&pair[bytes..]);
    }
    let plane = |data, stride| av::VideoPlane { data, stride };
    Ok(Decoded {
        frame: av::VideoFrame {
            pts: Some(pts),
            planes: vec![
                plane(y, w * bytes),
                plane(u, cw * bytes),
                plane(v, cw * bytes),
            ],
        },
        size: [w, h],
        format: if bits == 8 {
            av::PixelFormat::Yuv420P
        } else {
            av::PixelFormat::Yuv420P10Le
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nal_boundaries() {
        let mut data = &[0, 2, 12, 34, 0, 4, 1][..];
        assert_eq!(unit(&mut data, 2).unwrap(), [12, 34]);
        assert!(unit(&mut data, 2).is_err());
        let mut config = vec![0; 23];
        config[0] = 1;
        config[21] = 3;
        config[22] = 1;
        config.extend_from_slice(&[32, 0, 1, 0, 2, 64, 1]);
        let (size, units) = hevc_config(&config).unwrap();
        assert_eq!(size, 4);
        assert_eq!(units[0], [64, 1]);
        config.pop();
        assert!(hevc_config(&config).is_err());
    }

    #[test]
    fn surface_layout_and_presentation_order() {
        let mut frames = Vec::new();
        for pts in [0, 3, 1, 2] {
            frames.push(
                read(Some(pts), (0, 0, 2, 2), 8, |p| {
                    p.luma.fill(16);
                    p.chroma.copy_from_slice(&[100, 150]);
                    Ok(())
                })
                .unwrap(),
            );
        }
        assert!(ordered(&mut frames, false).is_none());
        for pts in 0..4 {
            let d = ordered(&mut frames, true).unwrap();
            assert_eq!(d.frame.pts, Some(pts));
            assert_eq!(d.frame.planes[1].data, [100]);
            assert_eq!(d.frame.planes[2].data, [150]);
        }
        let d = read(Some(1), (0, 0, 2, 2), 10, |p| {
            p.luma.copy_from_slice(&[0, 16, 0, 235, 0, 16, 0, 235]);
            p.chroma.copy_from_slice(&[0, 128, 0, 128]);
            Ok(())
        })
        .unwrap();
        let rgb = super::super::rgb(&d.frame, d.size, d.format, d.size).unwrap();
        assert_eq!(rgb[..6], [0, 0, 0, 255, 255, 255]);
    }

    #[test]
    fn missing_render_node_reports_an_error() {
        if fs::read_dir("/dev/dri").is_ok_and(|mut nodes| {
            nodes.any(|e| e.is_ok_and(|e| e.file_name().as_encoded_bytes().starts_with(b"renderD")))
        }) {
            return;
        }
        assert!(display().is_err());
    }
}
