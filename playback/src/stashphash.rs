//! A stash-box-compatible 64-bit perceptual video hash.
//!
//! This reproduces the "PHASH" algorithm stashapp/stash computes per scene
//! (`pkg/hash/videophash`, backed by `corona10/goimagehash`'s
//! `PerceptionHash`), so a pichouse-computed hash can be compared against a
//! stash-box-stored fingerprint by Hamming distance. See issue #38 on the
//! "Stash metadata backfill" Gitea milestone for the full algorithm notes.

use anyhow::{ensure, Context, Result};
use fast_image_resize::images::{Image as FirImage, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::RgbImage;
use std::f64::consts::PI;
use std::path::Path;
use std::process::Command;

const GRID: u32 = 5;
const SCREENSHOT_COUNT: u32 = GRID * GRID;
const TILE_WIDTH: u32 = 160;
const SPRITE_SIDE: u32 = 64;
const DCT_BLOCK: usize = 8;
const START_FRAC: f64 = 0.05;
const SPAN_FRAC: f64 = 0.9;

/// Compute the stash-box-compatible perceptual hash of the video at `path`.
/// `duration_ms` is the video's duration, used to place the 25 screenshots.
pub fn video_phash(path: &Path, duration_ms: i64) -> Result<u64> {
    video_phash_cancellable(path, duration_ms, || false)
}

/// Check for cancellation before each FFmpeg operation.
pub fn video_phash_cancellable(path: &Path, duration_ms: i64, cancelled: impl Fn() -> bool) -> Result<u64> {
    ensure!(duration_ms > 0, "Video has no known duration");
    let duration_s = duration_ms as f64 / 1000.0;
    let tiles = grab_screenshots(path, duration_s, cancelled)?;
    let sprite = assemble_sprite(&tiles)?;
    let resized = resize_rgb(&sprite, SPRITE_SIDE, SPRITE_SIDE)?;
    let gray = to_grayscale(&resized, SPRITE_SIDE as usize);
    let dct = dct2d(&gray, SPRITE_SIDE as usize);
    let block = top_left_block(&dct, SPRITE_SIDE as usize, DCT_BLOCK);
    let median = median_of(&block);
    Ok(pack_bits(&block, median))
}

/// The number of differing bits between two 64-bit hashes.
#[inline]
pub fn hamming(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// The timestamp, in seconds, of screenshot `i` of [`SCREENSHOT_COUNT`].
fn screenshot_time(i: u32, duration_s: f64) -> f64 {
    START_FRAC * duration_s + i as f64 * (SPAN_FRAC * duration_s / SCREENSHOT_COUNT as f64)
}

/// Grab [`SCREENSHOT_COUNT`] screenshots, each scaled to width [`TILE_WIDTH`]
/// with the aspect ratio kept. All tiles must decode to the same size.
fn grab_screenshots(path: &Path, duration_s: f64, cancelled: impl Fn() -> bool) -> Result<Vec<RgbImage>> {
    let mut tiles = Vec::with_capacity(SCREENSHOT_COUNT as usize);
    let mut tile_size = None;
    for i in 0..SCREENSHOT_COUNT {
        ensure!(!cancelled(), "Fingerprint generation cancelled");
        let t = screenshot_time(i, duration_s);
        let tile = grab_one_screenshot(path, t, i)?;
        match tile_size {
            None => tile_size = Some((tile.width(), tile.height())),
            Some(size) => ensure!(
                size == (tile.width(), tile.height()),
                "Screenshot {i} has a different size than screenshot 0"
            ),
        }
        tiles.push(tile);
    }
    Ok(tiles)
}

fn grab_one_screenshot(path: &Path, t: f64, i: u32) -> Result<RgbImage> {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-ss"])
        .arg(format!("{t:.3}"))
        .args(["-protocol_whitelist", "file", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={TILE_WIDTH}:-2"),
            "-f",
            "image2pipe",
            "-vcodec",
            "bmp",
            "-",
        ])
        .output()
        .context("Cannot start ffmpeg")?;
    ensure!(
        output.status.success(),
        "ffmpeg failed on screenshot {i}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let img = image::load_from_memory(&output.stdout)
        .with_context(|| format!("Cannot decode screenshot {i}"))?;
    Ok(img.to_rgb8())
}

/// Paste every tile into one `GRID` x `GRID` sprite, in row-major order.
fn assemble_sprite(tiles: &[RgbImage]) -> Result<RgbImage> {
    ensure!(
        tiles.len() == (SCREENSHOT_COUNT as usize),
        "Expected {SCREENSHOT_COUNT} screenshots, got {}",
        tiles.len()
    );
    let (tw, th) = (tiles[0].width(), tiles[0].height());
    ensure!(tw > 0 && th > 0, "Screenshot has zero size");
    let mut sprite = RgbImage::new(tw * GRID, th * GRID);
    for (i, tile) in tiles.iter().enumerate() {
        let i = i as u32;
        let (col, row) = (i % GRID, i / GRID);
        image::imageops::overlay(&mut sprite, tile, (col * tw) as i64, (row * th) as i64);
    }
    Ok(sprite)
}

/// Resize an RGB8 image to exactly `nw` x `nh`, not preserving aspect ratio.
fn resize_rgb(img: &RgbImage, nw: u32, nh: u32) -> Result<RgbImage> {
    let (w, h) = (img.width(), img.height());
    let src =
        ImageRef::new(w, h, img.as_raw(), PixelType::U8x3).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut dst = FirImage::new(nw, nh, PixelType::U8x3);
    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
    resizer
        .resize(&src, &mut dst, &opts)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    RgbImage::from_raw(nw, nh, dst.into_vec())
        .ok_or_else(|| anyhow::anyhow!("Resized buffer has the wrong size"))
}

/// Grayscale, as a flat row-major `side * side` grid, using standard luma
/// weights (`0.299*r + 0.587*g + 0.114*b`).
fn to_grayscale(img: &RgbImage, side: usize) -> Vec<f64> {
    let mut gray = vec![0.0; side * side];
    for (x, y, pixel) in img.enumerate_pixels() {
        let [r, g, b] = pixel.0;
        gray[y as usize * side + x as usize] =
            0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
    }
    gray
}

/// The `n x n` unscaled 1D DCT-II matrix, row-major: `m[k*n+x] = cos(pi/n *
/// (x+0.5) * k)`.
fn dct_matrix(n: usize) -> Vec<f64> {
    let mut m = vec![0.0; n * n];
    for k in 0..n {
        for x in 0..n {
            m[k * n + x] = (PI / n as f64 * (x as f64 + 0.5) * k as f64).cos();
        }
    }
    m
}

/// The unscaled, separable 2D DCT-II of a flat row-major `n x n` grid.
/// `out[u*n+k]` is the coefficient at vertical frequency `u`, horizontal
/// frequency `k`.
fn dct2d(gray: &[f64], n: usize) -> Vec<f64> {
    let m = dct_matrix(n);
    // Rows first: tmp[r*n+k] = sum_x m[k*n+x] * gray[r*n+x].
    let mut tmp = vec![0.0; n * n];
    for r in 0..n {
        for k in 0..n {
            let mut s = 0.0;
            for x in 0..n {
                s += m[k * n + x] * gray[r * n + x];
            }
            tmp[r * n + k] = s;
        }
    }
    // Then columns: out[u*n+k] = sum_r m[u*n+r] * tmp[r*n+k].
    let mut out = vec![0.0; n * n];
    for k in 0..n {
        for u in 0..n {
            let mut s = 0.0;
            for r in 0..n {
                s += m[u * n + r] * tmp[r * n + k];
            }
            out[u * n + k] = s;
        }
    }
    out
}

/// The top-left `block x block` corner of a flat `n x n` grid, flattened
/// row-major.
fn top_left_block(grid: &[f64], n: usize, block: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(block * block);
    for row in 0..block {
        for col in 0..block {
            out.push(grid[row * n + col]);
        }
    }
    out
}

/// The median of a slice of `f64`. For an even length, the average of the
/// two middle values once sorted.
fn median_of(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 0 {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    } else {
        sorted[n / 2]
    }
}

/// Build the 64-bit hash: bit `(63 - idx)` is set when `flat[idx] >
/// median`, for `idx` in `0..64`.
fn pack_bits(flat: &[f64], median: f64) -> u64 {
    let mut hash = 0u64;
    for (idx, &v) in flat.iter().enumerate().take(64) {
        if v > median {
            hash |= 1u64 << (63 - idx);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_precedes_the_first_frame() {
        let err = video_phash_cancellable(Path::new("unused.mp4"), 1000, || true).unwrap_err();
        assert_eq!(err.to_string(), "Fingerprint generation cancelled");
    }

    const EPS: f64 = 1e-6;

    fn approx_eq(a: &[f64], b: &[f64]) {
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b) {
            assert!((x - y).abs() < EPS, "{x} != {y}");
        }
    }

    #[test]
    fn dct_matrix_matches_hand_computed_values() {
        // N=4, hand-computed unscaled DCT-II of [1, 2, 3, 4].
        let m = dct_matrix(4);
        let x = [1.0, 2.0, 3.0, 4.0];
        let out: Vec<f64> = (0..4)
            .map(|k| (0..4).map(|n| m[k * 4 + n] * x[n]).sum())
            .collect();
        approx_eq(&out, &[10.0, -3.154_322_031, 0.0, -0.224_170_763]);
    }

    #[test]
    fn dct2d_matches_hand_computed_2x2() {
        // N=2, hand-computed unscaled 2D DCT-II of [[1,2],[3,4]].
        let out = dct2d(&[1.0, 2.0, 3.0, 4.0], 2);
        approx_eq(&out, &[10.0, -1.414_213_562, -2.828_427_125, 0.0]);
    }

    #[test]
    fn median_of_even_length_averages_middle_two() {
        assert_eq!(median_of(&[1.0, 3.0, 2.0, 4.0]), 2.5);
    }

    #[test]
    fn median_of_odd_length_is_the_middle_value() {
        assert_eq!(median_of(&[5.0, 1.0, 3.0]), 3.0);
    }

    #[test]
    fn pack_bits_sets_the_dc_bit_only_when_all_other_values_are_zero() {
        let mut flat = vec![0.0; 64];
        flat[0] = 1000.0;
        assert_eq!(pack_bits(&flat, 0.0), 1u64 << 63);
    }

    #[test]
    fn hamming_counts_differing_bits() {
        assert_eq!(hamming(0b1011, 0b0010), 2);
        assert_eq!(hamming(0, 0), 0);
    }

    #[test]
    fn constant_sprite_sets_the_dc_bit() {
        // A uniform image has an exact DCT-II identity: every coefficient
        // except the DC term (index 0) is exactly zero in real-number math,
        // for any grid size. In `f64` arithmetic the other coefficients land
        // at floating-point noise instead of bit-exact zero, so this checks
        // "near zero" rather than "equal to zero", and only asserts the one
        // bit the DC term's size guarantees: it dwarfs the noise, so it is
        // always above the median and its bit is always set.
        let gray = vec![128.0; (SPRITE_SIDE as usize) * (SPRITE_SIDE as usize)];
        let dct = dct2d(&gray, SPRITE_SIDE as usize);
        let block = top_left_block(&dct, SPRITE_SIDE as usize, DCT_BLOCK);
        let median = median_of(&block);
        assert!(median.abs() < 1e-6, "expected a near-zero median, got {median}");
        let hash = pack_bits(&block, median);
        assert_eq!(hash & (1u64 << 63), 1u64 << 63, "the DC bit must be set");
    }

    #[test]
    #[ignore = "Requires ffmpeg and a real video clip"]
    fn real_clip_hashes_to_a_stable_value() {
        let base = std::path::PathBuf::from(std::env::var_os("PICHOUSE_VIDEO_TEST_DIR").unwrap());
        let clip = base.join("metadata-test.mkv");
        let h1 = video_phash(&clip, 250).unwrap();
        let h2 = video_phash(&clip, 250).unwrap();
        assert_eq!(h1, h2);
    }
}
