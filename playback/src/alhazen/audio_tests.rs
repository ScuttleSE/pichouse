//! See HANDOFF.md for the test clip and the output format.
use super::*;
use alhazen_core::audio::NullOutput;
use std::{thread, time::Instant};

fn clip() -> PathBuf {
    std::env::var_os("PICHOUSE_SYNC_CLIP").unwrap().into()
}

#[test]
#[ignore = "Requires the mono test clip and a machine without an audio device"]
fn unavailable_output() {
    let mut player = open(clip(), Config::default()).unwrap();
    assert!(!player.status().audio_active);
    player.command(Command::Play);
    let start = Instant::now();
    loop {
        let update = player.poll().unwrap();
        for warning in update.warnings {
            eprintln!("{warning}");
        }
        if update
            .frame
            .is_some_and(|frame| frame.pts > Duration::from_millis(100))
        {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "Requires the 180 s mono test clip"]
fn audio_clock() {
    let device = NullOutput::new(48_000, 2);
    let mut cfg = config(Config::default());
    cfg.audio_output = AudioOutputConfig::Null(device.clone());
    let mut player = open_config(clip(), cfg).unwrap();
    assert!(player.status().audio_active);
    player.command(Command::Play);
    let start = Instant::now();
    let mut peak = Duration::ZERO;
    let mut peak_at = Duration::ZERO;
    let mut samples = Vec::new();
    let mut heard = false;
    let mut paused = false;
    let mut sought = false;
    let mut silence = 0;
    let mut resumed = false;
    loop {
        let update = player.poll().unwrap();
        let status = player.status();
        let pos = status.position.as_secs_f64();
        assert!(status.audio_active);
        assert!(start.elapsed() < Duration::from_secs(220));
        if let Some(frame) = update.frame {
            if pos > 12.0 && pos < 179.0 {
                let delta = status.position.abs_diff(frame.pts);
                if delta > peak {
                    peak = delta;
                    peak_at = status.position;
                }
                samples.push(status.position.as_secs_f64() - frame.pts.as_secs_f64());
            }
        }
        if status.state == State::Ended {
            break;
        }
        if !paused && pos > 1.0 {
            assert!(heard);
            player.command(Command::Pause);
            let at = player.status().position;
            for _ in 0..10 {
                assert!(device.pull(480).iter().all(|&v| v == 0.));
            }
            assert_eq!(at, player.status().position);
            player.command(Command::Play);
            paused = true;
        } else if !sought && pos > 2.0 {
            player.command(Command::Seek(Duration::from_secs(9)));
            sought = true;
            continue;
        }
        // Each callback consumes 10 ms of simulated device time.
        let out = device.pull(480);
        let sound = out.iter().any(|v| v.abs() > 0.001);
        if !paused {
            heard |= sound;
        }
        if sought && pos < 10.5 {
            assert!(!sound, "Pre-seek audio in the silent interval at {pos}");
            silence += 1;
        }
        if pos > 12.0 && sound {
            resumed = true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(paused && sought && silence >= 100 && resumed);
    eprintln!("{} frames, peak offset {peak:?} at {peak_at:?}", samples.len());
    assert!(samples.len() > 3900);
    let mean_ms = |values: &[f64]| values.iter().sum::<f64>() * 1000. / values.len() as f64;
    let drift = mean_ms(&samples[samples.len() - 250..]) - mean_ms(&samples[..250]);
    eprintln!(
        "{} frames, peak offset {peak:?}, change in mean offset {drift:.2} ms",
        samples.len()
    );
    assert!(peak < Duration::from_millis(80) && drift.abs() < 40.);
}
