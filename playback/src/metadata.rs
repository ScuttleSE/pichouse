use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::{path::Path, process::Command};

// Use the same local container list for playback, metadata and full media checks.
pub(crate) const LOCAL_FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpegts,avi,asf,mpeg,flv";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_fields_and_cover_art() {
        let data = serde_json::json!({"streams":[
            {"codec_type":"video","disposition":{"attached_pic":1}},
            {"codec_type":"video","width":0,"avg_frame_rate":"0/0","duration":"0",
             "side_data_list":[{"rotation":-90}]}
        ]});
        let m = parse(&data).unwrap();
        assert_eq!(
            m,
            VideoMetadata {
                duration_ms: Some(0),
                rotation_cw: Some(90),
                ..Default::default()
            }
        );
        assert!(parse(&serde_json::json!({"streams":[{"codec_type":"audio"}]})).is_err());
    }

    #[test]
    #[ignore = "Requires ffprobe and the two test clips"]
    fn local_clips() {
        let base = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
        let m = probe(&base.join("metadata-rotated.mp4")).unwrap();
        assert_eq!(
            (m.width, m.height, m.rotation_cw),
            (Some(64), Some(96), Some(270))
        );
        assert_eq!(
            (m.fps, m.duration_ms, m.audio_codec),
            (Some(24.), Some(250), None)
        );
        let m = probe(&base.join("metadata-test.mkv")).unwrap();
        assert_eq!((m.width, m.height, m.fps), (Some(96), Some(64), Some(25.)));
        assert_eq!(m.audio_codec.as_deref(), Some("aac"));
        assert_eq!(m.video_codec.as_deref(), Some("mpeg4"));
        assert!(probe(&base.join("absent.mkv")).is_err());
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct VideoMetadata {
    pub duration_ms: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub rotation_cw: Option<i32>,
    pub fps: Option<f64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

/// Call this function on a worker. Limit stream analysis and permit local files only.
pub fn probe(path: &Path) -> Result<VideoMetadata> {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-protocol_whitelist", "file", "-format_whitelist", LOCAL_FORMATS,
            "-probesize", "262144", "-analyzeduration", "500000", "-of", "json", "-show_entries",
            "format=duration:stream=codec_type,codec_name,width,height,avg_frame_rate,r_frame_rate,duration:stream_disposition=attached_pic,default:stream_side_data=rotation:stream_tags=rotate", "-i"])
        .arg(path).output().context("Cannot start ffprobe")?;
    ensure!(output.status.success(), "Cannot read video metadata");
    parse(&serde_json::from_slice(&output.stdout)?)
}

fn parse(data: &Value) -> Result<VideoMetadata> {
    let streams = data["streams"].as_array().context("No streams")?;
    let track = |kind: &str| {
        streams
            .iter()
            .rev()
            .filter(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1)
            .max_by_key(|s| s["disposition"]["default"] == 1)
    };
    let video = track("video").context("No video track")?;
    let codec = |v: &Value| v["codec_name"].as_str().map(String::from);
    let dimension = |v: &Value| u32::try_from(v.as_u64()?).ok().filter(|n| *n > 0);
    let rate = |v: &Value| {
        let (a, b) = v.as_str()?.split_once('/')?;
        let fps = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
        (fps.is_finite() && fps > 0.).then_some(fps)
    };
    let duration_ms = [&data["format"]["duration"], &video["duration"]]
        .into_iter()
        .find_map(|v| {
            let seconds = v.as_str()?.parse::<f64>().ok()?;
            (seconds.is_finite() && seconds >= 0.).then(|| (seconds * 1000.).round() as i64)
        });
    let rotation_cw = video["side_data_list"]
        .as_array()
        .and_then(|list| list.iter().find_map(|s| s["rotation"].as_i64()))
        .map(|angle| -(angle % 360))
        .or_else(|| video["tags"]["rotate"].as_str()?.parse().ok())
        .map(|angle| angle.rem_euclid(360) as i32);
    Ok(VideoMetadata {
        duration_ms,
        width: dimension(&video["width"]),
        height: dimension(&video["height"]),
        rotation_cw,
        fps: rate(&video["avg_frame_rate"]).or_else(|| rate(&video["r_frame_rate"])),
        video_codec: codec(video),
        audio_codec: track("audio").and_then(codec),
    })
}
