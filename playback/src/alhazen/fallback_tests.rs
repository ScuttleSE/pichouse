use super::*;
use alhazen_core::Error;
use std::fs;

#[test]
fn only_retry_container_errors_when_external_decoders_are_enabled() {
    let enabled = Config::default();
    let disabled = Config {
        disable_external_decoders: true,
        ..enabled
    };
    for error in [Error::Demux("mp4".into()), Error::UnsupportedContainer] {
        let error = anyhow::Error::new(error).context("open");
        assert!(retry_container(&error, enabled));
        assert!(!retry_container(&error, disabled));
    }
    for error in [
        Error::Io(std::io::ErrorKind::PermissionDenied.into()),
        Error::Decode("video".into()),
        Error::UnsupportedCodec {
            codec: "unknown".into(),
            tried_backends: vec![],
        },
    ] {
        assert!(!retry_container(&error.into(), enabled));
    }
}

#[test]
#[ignore = "Gitea supplies an MP4 file with AAC audio"]
fn recover_oversized_audio_box() {
    let dir = PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
    let source = dir.join("clip.m4v");
    let options = Config {
        disable_audio: true,
        software_only: true,
        ..Config::default()
    };
    let original = open(source.clone(), options).unwrap();
    assert!(!matches!(
        original.status().decoder,
        Some("ffmpeg-cpu" | "ffmpeg-vaapi")
    ));
    drop(original);

    // Change only the esds size in a copy. The AAC data and the video packets stay intact.
    let mut bytes = fs::read(source).unwrap();
    let mp4a = bytes.windows(4).rposition(|tag| tag == b"mp4a").unwrap();
    let parent_size = u32::from_be_bytes(bytes[mp4a - 4..mp4a].try_into().unwrap());
    let child = mp4a + 32;
    assert_eq!(&bytes[child + 4..child + 8], b"esds");
    bytes[child..child + 4].copy_from_slice(&(parent_size + 1).to_be_bytes());
    let path = dir.join("oversized-audio.mp4");
    fs::write(&path, &bytes).unwrap();
    let disabled = Config {
        disable_external_decoders: true,
        ..options
    };
    let error = open(path.clone(), disabled)
        .err()
        .expect("Alhazen accepted an oversized box");
    assert!(
        error
            .to_string()
            .contains("mp4a box contains a box with a larger size than it"),
        "{error:#}"
    );
    let mut player = open(path.clone(), options).unwrap();
    let status = player.status();
    assert_eq!(status.decoder, Some("ffmpeg-cpu"));
    assert!(!status.audio_active && status.seekable);
    let preview = crate::frame_at(&mut *player, Duration::from_secs(2), || false).unwrap();
    let exact = crate::selected_frame(&path, preview.pts, None, || false).unwrap();
    assert_eq!(preview.pts, exact.pts);
    assert_eq!(exact.size(), (320, 192));
    assert_eq!(crate::poster(&path, || false).unwrap().size(), exact.size());
    assert!(fs::read(&path).unwrap() == bytes);
    drop(player);
    check_audio(&path);
    fs::remove_file(&path).unwrap();

    let broken = dir.join("missing-moov.mp4");
    fs::write(&broken, &bytes[..32]).unwrap();
    let error = open(broken.clone(), options)
        .err()
        .expect("Missing movie metadata");
    let message = error.to_string();
    assert!(
        message.contains("Alhazen:") && message.contains("FFmpeg:"),
        "{message}"
    );
    fs::remove_file(broken).unwrap();
}

fn check_audio(path: &std::path::Path) {
    use alhazen_core::audio::NullOutput;
    use std::time::Instant;

    let options = Config { software_only: true, ..Config::default() };
    let device = NullOutput::new(48_000, 2);
    let mut cfg = config(options);
    cfg.audio_output = AudioOutputConfig::Null(device.clone());
    let mut player = legacy::open_config(path, options, cfg).unwrap();
    assert!(player.status().audio_active);
    player.command(Command::Play);
    let start = Instant::now();
    loop {
        player.poll().unwrap();
        if device.pull(480).iter().any(|sample| sample.abs() > 0.001) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "No AAC samples");
        std::thread::sleep(Duration::from_millis(10));
    }
}
