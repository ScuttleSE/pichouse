//! Check the same decoder as the viewer. Keep all checks separate from active playback.
#[cfg(any(feature = "alhazen", feature = "test-backend"))]
use crate::{frame_at, open, Config};
use std::{
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

#[derive(Default)]
pub struct Results {
    pub metadata: Option<String>,
    pub playback: Option<String>,
    pub thumbnail: Option<String>,
    pub full: Option<String>,
}

#[cfg(not(any(feature = "alhazen", feature = "test-backend")))]
pub fn check(_: &Path, _: bool, _: Option<i64>, _: impl Fn() -> bool) -> Result<Results, String> {
    Err("Video playback is unavailable.".into())
}

#[cfg(any(feature = "alhazen", feature = "test-backend"))]
pub fn check(
    path: &Path,
    full: bool,
    poster_us: Option<i64>,
    cancelled: impl Fn() -> bool,
) -> Result<Results, String> {
    let mut results = Results::default();
    if let Err(e) = crate::probe(path) {
        if e.downcast_ref::<std::io::Error>().is_some() {
            return Err(format!("{e:#}"));
        }
        results.metadata = Some(format!("{e:#}"));
    }
    if cancelled() {
        return Ok(results);
    }
    let config = Config {
        disable_audio: true,
        max_output_size: Some((640, 640)),
        ..Config::default()
    };
    match open(path.to_owned(), config) {
        Err(e) => {
            results.playback = Some(format!("{e:#}"));
            results.thumbnail = Some(format!("Cannot open the video: {e:#}"));
        }
        Ok(mut player) => {
            let status = player.status();
            let mut targets = vec![Duration::ZERO];
            if let Some(duration) = status
                .duration
                .filter(|d| status.seekable && d.as_secs() >= 1)
            {
                targets.extend([duration / 2, duration.mul_f64(0.9)]);
            }
            for target in targets {
                if cancelled() {
                    return Ok(results);
                }
                let sample = if status.seekable {
                    frame_at(player.as_mut(), target, &cancelled)
                } else {
                    crate::extract::read_frame(player.as_mut(), target, false, &cancelled)
                };
                if let Err(e) = sample {
                    results.playback = Some(format!("At {:.2} s: {e:#}", target.as_secs_f64()));
                    break;
                }
            }
            if cancelled() {
                return Ok(results);
            }
            let poster = if let Some(us) = poster_us {
                drop(player);
                crate::selected_frame(
                    path,
                    Duration::from_micros(us.max(0) as u64),
                    config.max_output_size,
                    &cancelled,
                )
            } else {
                crate::poster::extract(player.as_mut(), &cancelled)
            };
            results.thumbnail = poster.err().map(|e| format!("{e:#}"));
        }
    }
    if full && !cancelled() {
        results.full = decode_all(path, &cancelled)?;
    }
    Ok(results)
}

// Decode every video and audio stream at decoder speed. The null muxer discards all output.
fn decode_all(path: &Path, cancelled: impl Fn() -> bool) -> Result<Option<String>, String> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-err_detect",
            "explode",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpegts,avi,asf,mpeg,flv",
            "-threads",
            "2",
            "-i",
        ])
        .arg(path)
        .args(["-map", "0:V", "-map", "0:a?", "-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot start FFmpeg: {e}"))?;
    let mut stderr = child.stderr.take().unwrap();
    let reader = thread::spawn(move || {
        let mut bytes = vec![];
        let _ = stderr.by_ref().take(2048).read_to_end(&mut bytes);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        String::from_utf8_lossy(&bytes).trim().to_owned()
    });
    let status = loop {
        if cancelled() {
            let _ = child.kill();
            break child.wait();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(e);
            }
        }
    };
    let error = reader.join().unwrap_or_default();
    let status = status.map_err(|e| format!("Cannot read the FFmpeg result: {e}"))?;
    if cancelled() || status.success() {
        return Ok(None);
    }
    Ok(Some(if error.is_empty() {
        format!("FFmpeg stopped: {status}")
    } else {
        error
    }))
}
