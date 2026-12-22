# Handoff

## Current task: local video support, 22 December 2026

**Next: Verify [#30](https://git.hemmalab.se/scuttle/pichouse/issues/30) on the test machine. Check scrolling for #22.**
This is the last implementation task in [Video milestone 2](https://git.hemmalab.se/scuttle/pichouse/milestone/41).
The user wants photos and videos in the same library. Most videos are MP4 or MKV files on a NAS.
The user selected Alhazen. Do not repeat the engine evaluation.

Read `AGENTS.md` and `GPUI_PORT.md` first. Check `git status -sb` before you edit files.
Tell the user which files you plan to change and why. Wait for agreement as `AGENTS.md` requires.

### Status and user tests

| Issue | Commit | Result |
| --- | --- | --- |
| #18 | `f779f2f` | The user confirmed MP4 and MKV discovery. |
| #22 | `bc050c1`, `dac8e8a` | The user confirmed thumbnails after the fix for repeated cancellations in a stationary grid. |
| #25 | `4534d79` | The user confirmed that the build with badges and media filters works. |
| #30 | See `git log --grep='#30'` | Local tests passed. The GUI test remains open. |

All four Gitea issues remain open. The comments record progress and user results. Update the relevant issues as work progresses.
The user did not report separate scrolling measurements. The build machine has no display. The user tests on Sway and Wayland.
The last local binary is `target/pichouse-video-30-linux-amd64` (0.3.43). Preserve it for the user.
The standard release suite passed 182 tests and skipped nine. Both video database tests passed with local clips.
The thumbnail worker returned no frame for the rotated MPEG-4 Part 2 test clip. The H.264 version passed all three worker tests.
Both clips had the same dimensions, rotation and duration. Use H.264 for the cache test. Record the other result under #22.

### Milestone 2 review

- #18: The migration, discovery and metadata tests passed. The user confirmed discovery.
- #22: The user confirmed thumbnails. Check scrolling with NAS files. The build machine has no display.
- #25: The filter and badge tests passed. The user confirmed the build.
- #30: Tests cover mixed albums, manual tags, search, pins, exclusions, date rules and photo-only queries.
  A video without a capture date uses its file modification date for virtual album rules. A video without either date matches neither limit.
  The AI command uses the first selected photo in view order. The tag dialog sends only photos with hashes to PTR.
  Check mixed selections in the grid and New Files. Check video-only selections and photo editing. Do not start milestone 3.

### Original scope of #30

1. Check normal and squashed albums, manual tags, file name search and exact `tag:` search with mixed media.
   Start with `src/db/albums.rs`, `src/db/tags.rs`, `src/ui/grid.rs`, `src/ui/newfiles.rs` and `src/ui/properties.rs`.
2. Check manual membership, pins, exclusions and applicable rules in `src/db/virtual_albums.rs`.
   See `virtual_album_member_sql`, `build_membership_sql`, `rule_clause` and the existing tests.
   Ask the user if a rule has unclear video semantics. Keep unknown metadata distinct from zero.
3. Test photo-only, video-only and mixed selections. Check menus, keyboard actions, tool actions and background queries.
   Check `src/ui/gridmenu.rs`, `src/ui/root.rs`, `src/ui/editor.rs`, `src/ui/export.rs` and the scan jobs.
   Keep videos outside photo edits, image AI, both face scanners and perceptual duplicate comparisons.
   Some paths already exclude videos. Verify the current behavior before you change it.
4. Use temporary profiles and database copies. Preserve photo behavior and performance. Avoid full video reads and UI thread I/O.
   Give the user a local test binary before CI finishes. Record results in #30.

### Local test builds

The user wants a separate release binary for each test. CI is slow. Keep earlier binaries in `target/`.
The root build needs NASM and ALSA development files. This machine has a temporary NASM installation.
Use these commands from the repository if the temporary installation still exists:

```sh
export PATH="/tmp/opencode/pichouse-tools/usr/bin:$PATH"
cargo test --release --locked --offline
cargo build --release --locked --offline --bin pichouse
install -m 755 target/release/pichouse target/pichouse-video-30b-linux-amd64
target/pichouse-video-30b-linux-amd64 --help
rm -rf target/debug/incremental
```

Use a new suffix for each revision. Give the user the absolute path and a short test procedure.
Check `origin/main` for a CI version commit before you start. Use a fast-forward merge when applicable. Do not change the version manually.

### Protect the working tree

- Work on `main`. Commit `6167a42` introduced the playback interface. CI subsequently changed the package version.
- This checkout has unfinished local shader edits in `video-test/Cargo.toml`, `video-test/src/{main,oxide,ui}.rs` and `video-test/src/oxide/va.rs`.
  It also has untracked `video-test/src/shader.rs` and `video-test/src/shader/` files. Other checkouts may lack these edits.
- The user paused that OxideAV experiment. Preserve the files. Do not stage, discard, finish or remove them during library integration.
  Stage only the files for the current task. The tracked CI workflow still builds `video-test` with `--locked`.
  The local experimental manifest may differ from its lockfile. Use a clean checkout for that CI check if necessary.

### What works today

- `playback/` contains `pichouse-playback`. The root application uses its metadata and poster interfaces.
  `playback/src/lib.rs` defines `Playback`, `Command`, `Status`, `Update`, `Config` and timestamped BGRA `Frame` values.
  Open a player on a worker. `poll()` returns warnings and a frame when due. The engine owns audio, buffering and timing.
- Keep engine imports inside `playback/src/alhazen.rs` and `playback/src/alhazen/`.
  Version 0.9.1 omits HEVC from automatic VA-API selection. `hevc.rs` registers the existing decoder as `vaapi-hevc`.
  Retain automatic output scaling and optional system FFmpeg fallback. Preserve `playback/LICENSE` and `playback/NOTICE` in distributions.
- `alhazen-test/` is the standalone client. Keep it for regression tests. Its egui window uses X11 or XWayland.
  Pichouse uses GPUI. Keep GUI types outside `playback/`. The client tests include a substitute player.
- The user verified seeking on a Radeon RX 7900 XTX. A 4K HEVC MKV played at 24 fps with 2478×1394 output and audio disabled.
  At full resolution with audio, Alhazen switched to `ffmpeg-cli` and maintained 23.9 fps. The player reported four dropped frames.
  These runs used different settings. See [#27](https://git.hemmalab.se/scuttle/pichouse/issues/27) for the measurements.
- `playback/src/metadata.rs` uses the system `ffprobe` for metadata. `playback/src/poster.rs` extracts a silent frame through `Playback`.
  Keep Alhazen types out of the scanner, database, cache and UI. Avoid a second playback engine in Pichouse.

### Approved video thumbnail design

- Use **one `video-thumbs.db` per profile**, under `db::data_dir()`. Open it lazily.
  Keep `thumbs-<N>.db`, face caches and Immich caches independent. Keep video metadata in `library.db`.
- Generate a poster on demand. Apply display rotation once. Fit the frame within **640 × 640 pixels** and preserve its aspect ratio.
  Reuse the same cached image at every grid size. Use the display renderer to scale it.
- The user approved the library ID, size and modification time as the cache key. Do not hash the entire video.
  Check rotation at lookup. Store the actual timestamp separately. A cache hit must not require opening the video.
- Use a dedicated background worker with bounded concurrency. Give visible items priority. Avoid duplicate jobs for the same key.
  Keep playback audio off during poster extraction. Stop stale work and reject stale results after file changes or profile switches.
- Provide separate video cache statistics and cleanup. Clearing this cache must preserve photos, video metadata, albums and tags.
  Keep the UI responsive if a file is missing, unreadable or unsupported. Show a placeholder and avoid repeated retries on every repaint.

### Implementation notes

1. **[#18](https://git.hemmalab.se/scuttle/pichouse/issues/18) — Index local videos and store metadata.**
   `photos.media_type` uses 0 for images and 1 for videos. `Photo.is_video` exposes this value.
   `src/db/videos.rs` stores metadata. `src/ui/bg.rs` starts one worker. A missing `ffprobe` leaves the work pending.
   Videos can have `scan_state = 2` and an empty hash. Do not use an empty hash as a cache key.
   `video_metadata` uses `photo_id` as its key. It stores `duration_ms`, dimensions, `rotation_cw`, `fps`, codecs and a failure flag.
   `src/scan.rs` and `src/reconcile.rs` separate discovery from image decoding. Enabling discovery resets the directory scan caches.

2. **[#22](https://git.hemmalab.se/scuttle/pichouse/issues/22) — Implement the separate cache described above.**
   `src/db/video_thumbs.rs` stores JPEG data. `src/ui/video_thumbs.rs` owns the worker and the images for each view.
   Use the first frame for clips shorter than one second. Otherwise request 10% of the duration, up to 30 seconds.
   Set `PICHOUSE_POSTER_CLIP` to an absolute video path for the poster tests.
   Run `cargo test --release --bin pichouse video_thumbs -- --include-ignored`.

3. **[#25](https://git.hemmalab.se/scuttle/pichouse/issues/25) — Add grid badges and filters.**
   `Grid` owns the shared filter. `Root` sends changes to New Files. Both views use `grid_cell::video_badges`.
   `Library::video_durations` reads cached durations in batches on a background thread.
   Keep video requests in `PosterViewport`. GPUI calls `render_rows` to measure row zero. Those calls can cancel valid requests.

Defer the embedded GPUI viewer to [milestone 3](https://git.hemmalab.se/scuttle/pichouse/milestone/39).
Defer custom posters, timeline previews, video AI and video duplicate detection. Do not remove either test app in this phase.

### Additional tests

- The user approved automatic discovery. Settings → Library Folders has a switch. Disabling discovery preserves indexed videos.
- Local tests passed for migration, mixed folders, video-only folders, replacement, return, corrupt files and metadata reuse.
  To repeat the clip tests, use a temporary folder. Set `PICHOUSE_VIDEO_TEST_DIR` to its absolute path.
  Run these commands in that folder:

      ffmpeg -f lavfi -i color=size=64x96:rate=24 -t 0.25 -c:v mpeg4 metadata-test.mp4
      ffmpeg -display_rotation:v:0 90 -i metadata-test.mp4 -c copy metadata-rotated.mp4
      ffmpeg -f lavfi -i color=size=96x64:rate=25 -f lavfi -i anullsrc -t 0.5 -c:v mpeg4 -c:a aac metadata-test.mkv

  Run `cargo test --release --lib db::videos -- --include-ignored` from the repository.
  Run `cargo test --release --manifest-path playback/Cargo.toml -- --include-ignored` there too.
- Use temporary profiles and database copies. Test migration twice, unchanged directories, mixed folders, missing files, replacement and return.
  Test a portrait clip, a short clip, a silent clip, a corrupt file and an unsupported codec.
- Verify that a second view and a grid size change cause no additional extraction. Check profile isolation and independent cache cleanup.
  Measure responsiveness and worker limits. Use a substitute backend to count opens and seeks. Test on the user's machine with real clips.
- Run relevant tests and a release build. The root Cargo commands do not cover the standalone packages.
  Use `cargo test --release --manifest-path playback/Cargo.toml` and `cargo test --release --locked --manifest-path alhazen-test/Cargo.toml` for playback changes.
  Use `alhazen-test/target/release/alhazen-test --stats` for manual playback checks.
- Some original issue descriptions still refer to OxideAV or per-size photo caches.
  Record results against the relevant issues. Keep private paths and credentials out of reports.

## Earlier GPUI handoff

The GPUI port is complete and merged to `main`. The GTK UI is removed.
The user tests the release builds and reports bugs.

## State

- Branch: `main`. CI builds on each push to `main`.
- The UI is in `src/ui/` (GPUI). Read `GPUI_PORT.md` first. It has the
  conventions, the pitfalls, and the open items.
- The non-UI code is the library crate (`src/lib.rs`).
- The user runs the binary on a different machine (Sway, Wayland).
- The UI is dark. The user wants it to stay dark.

## Open questions

- "Show source folder" showed an empty grid one time. The user said to
  ignore it for now.

## Working rules for this user

- Read `AGENTS.md`. Write in ASD-STE100 Strict.
- Tell the user the plan before you change files.
- Get data before a fix. When a cause is not clear, ask one question.
- Commit and push after each change.
- Run `rm -rf target/debug/incremental` after a test cycle.
