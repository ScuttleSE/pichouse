# Handoff

## Current state, 23 December 2026

**Gitea published [rolling build 0.3.65](https://git.hemmalab.se/scuttle/pichouse/releases/tag/rolling) with Problem Files.**
[Run 2658](https://git.hemmalab.se/scuttle/pichouse/actions/runs/2658) passed for `57e79a7`. CI recorded `0.3.65` in `4e26b34`.
Commit `073e60e` added the filters and media checks. `57e79a7` corrected the replacement test to use the full library check.
CI passed 204 standard tests and the separate video checks. The desktop checks for Problem Files and milestone 6 remain open.

### Problem Files desktop checks

1. Select **Tools → Check Media Files → Quick check**. Check progress and cancellation on the NAS.
2. Expand **Problem Files**. Check the categories, **Photos**, **Videos**, and the error details in **Pic Info**.
3. Use **Tools → Check Media Files → Full check** to check all video and audio streams with FFmpeg.
4. Check that a retry skips successful files. Use the toolbar **Full check** after you replace an image.

See `AGENTS.md` for the database and worker files. A decoder error alone does not prove file damage.

### Earlier builds

Gitea published rolling build 0.3.63 for video milestone 6.
[Run 2655](https://git.hemmalab.se/scuttle/pichouse/actions/runs/2655) passed for `01bf659`. CI recorded `0.3.63` in `48aa5c9`.
The user confirmed rolling build 0.3.61 for video milestone 5.
Gitea [run 2652](https://git.hemmalab.se/scuttle/pichouse/actions/runs/2652) passed for `72c0555`. CI recorded `0.3.61` in `8bb3e63`.
Video milestones 1 to 5 are complete. The sidebar checks remain separate.

### Next session

1. Read `AGENTS.md`, this section and `GPUI_PORT.md`. Use ASD-STE100 Strict.
2. Use Gitea Actions for builds and tests. Do not compile locally. Earlier commands below are historical references.
3. Check `git status -sb` and `origin/main`. Preserve the unfinished OxideAV changes in `video-test/`, including untracked shader files.
4. Check the desktop results for milestone 6 before you close issues #35 to #37. Ask for approval before file changes.
5. Commit and push only the intended files. Check the CI run for the source commit.

### [Video milestone 6 — Legacy video formats](https://git.hemmalab.se/scuttle/pichouse/milestone/44)

1. [#35](https://git.hemmalab.se/scuttle/pichouse/issues/35): `59e182b` added a separate FFmpeg adapter inside `playback/src/alhazen/`.
2. [#36](https://git.hemmalab.se/scuttle/pichouse/issues/36): CI checked MPEG-4, MJPEG and silent AVI files. It checked WMV2 with WMA in ASF.
3. [#37](https://git.hemmalab.se/scuttle/pichouse/issues/37): CI checked MPEG-1 and MPEG-2 program streams, FLV1 with MP3 and H.264 with AAC in FLV.

The adapter loads the FFmpeg 7 libraries from Debian 13. FFmpeg reads the container and decodes audio and video.
Alhazen 0.9.1 controls playback through `Player::open_with_demuxer`. Other formats retain the original playback path.
Run 2654 lost MP2 audio after a seek. `01bf659` starts MPEG seeks 750 ms earlier and limits recovery to 16 invalid audio packets.
Run 2655 still reported missing MP2 headers. The simulated audio device received sound after forward and backward seeks.

CI passed 203 standard tests. It checked discovery, metadata, posters, previews and frame extraction with 14 files.
CI checked resume and restart for WebM and all five new extensions. The seven audio tests used software decoding and a simulated device.
Resident memory ranged from 41.6 to 55.9 MiB. The test process used 20 cumulative CPU ticks in 4.43 seconds.
These measurements exclude GPUI, NAS access, hardware decoding and physical audio output.

### Desktop checks for 0.3.63

1. Install the matching FFmpeg libraries and `ffprobe`. Start Pichouse with `-v`.
2. Check discovery and thumbnails in an existing NAS folder. Open each new format. Compare MP4 and MKV playback.
3. Check synchronization before and after repeated seeks. Check mute, volume, previews, resume and restart.
4. Save a frame and select a thumbnail. Check both images after restart.
5. Change files during loading. Check decoder selection, startup time, seek time, CPU use and memory in the log.

### [Video milestone 5 — Additional Alhazen formats](https://git.hemmalab.se/scuttle/pichouse/milestone/43)

Gitea closed issues #32 to #34 and the milestone after desktop confirmation. The user gave no separate measurements.
Commit `2ae9371` added MOV, M4V, WebM, MTS, M2TS and TS. Commit `72c0555` corrected the MOV test rotation.
CI checked discovery, metadata, thumbnails, preview seeks and frame extraction for all six extensions. It also checked WebM resume and restart.
The samples used H.264 with AAC and VP9 with Opus. MTS and M2TS shared one sample. Alhazen reads H.264 and HEVC in transport streams.
For new extensions, review `src/scan.rs`, `src/reconcile.rs`, `src/ui/settings_folders.rs` and the `ffprobe` format list in `playback/src/metadata.rs`.
Use a new migration key for unchanged folders. See `KEY_VIDEO_FORMATS_V2` in `src/db/library.rs`. Extend `.gitea/test-video-formats.sh` and `src/db/videos.rs`.

### Sidebar changes

| Commit | Gitea result | Change |
| --- | --- | --- |
| `21e2398` | [2647 passed](https://git.hemmalab.se/scuttle/pichouse/actions/runs/2647) | Save sidebar width per profile. Show album paths under New folders. Hide unassigned folders with no present files. |
| `727eb13` | [2648 passed](https://git.hemmalab.se/scuttle/pichouse/actions/runs/2648) | Select multiple rows. Move them together. Show compatible actions. Confirm that album deletion preserves files on disk. |
| `0070619` | [2649 passed](https://git.hemmalab.se/scuttle/pichouse/actions/runs/2649) | Create a named album per folder or one shared album. Use CI/CD only. |

`src/ui/sidebar/folder_albums.rs` selects the destination. `Library::create_albums_for_folders` in `src/db/albums.rs` checks each original membership.
If a folder changed albums while the dialog was open, the transaction cancels all changes. The operation changes only the library database.
The tests cover separate parents, shared parents, unassigned folders, unchanged paths and transaction rollback. CI does not operate the GUI.

### Desktop checks for 0.3.59

Use a test album and folders with at least one photo or video each.

1. Drag the sidebar divider. Restart Pichouse. Check that the profile retains the width.
2. Right-click **Spain** under **Travel**. Select **Create Album from Folder**. Expect `Travel → Spain (album) → Spain (folder)`.
3. Select two folders with Ctrl-click. Select **Create One Album per Folder**. Check each name and original parent.
4. Select a range with Shift-click. Select **Create One Album for All Folders…**. Check the destination. Cancel once. Repeat with a name.
5. Check separate branches. The shared album uses the nearest common parent. An unassigned folder makes the destination **Top level**.
6. Drag a selected parent and child to another album. Check that they stay together. Check that virtual albums use a separate selection.
7. Delete a test album. Check that its files remain on disk. Check the parent labels under **New folders**.
8. If a folder is already gone from disk, run **Tools → Full Library Check**. Check that **New folders** hides it. Missing file records remain available.

## Video support history

**[Video milestone 3](https://git.hemmalab.se/scuttle/pichouse/milestone/39) is closed. All four issues are closed.**
The user confirmed the combined build and requested closure. CI set version `0.3.53` in `7a202d6`.
The user tested `/home/scuttle/pichouse/target/pichouse-video-29-linux-amd64` (0.3.52). Keep this binary for comparison.
The user wants photos and videos in the same library. Most videos are MP4 or MKV files on a NAS.
The user selected Alhazen. Do not repeat the engine evaluation.

Read `AGENTS.md` and `GPUI_PORT.md` first. Check `git status -sb` before you edit files.
Tell the user which files you plan to change and why. Wait for agreement as `AGENTS.md` requires.

### Video milestone 4

The user confirmed #15 in `b107fa7`. Commit `7da95ee` added #20, #24, #28 and #31. Gitea runs 2645 and 2646 passed.
The combined test binary used version `0.3.55`. CI published `0.3.56` for `7da95ee`. Preserve the earlier test binaries.
The user confirmed the combined build. Gitea shows all five issues and [the milestone](https://git.hemmalab.se/scuttle/pichouse/milestone/40) as closed.

| Issue | Requirements |
| --- | --- |
| [#15](https://git.hemmalab.se/scuttle/pichouse/issues/15) | Show a preview and timestamp at the pointer on the timeline. Cancel obsolete requests. Limit memory. Preserve playback position and audio. |
| [#20](https://git.hemmalab.se/scuttle/pichouse/issues/20) | Save the displayed frame at source resolution. Apply display rotation. Prevent overwrites. Verify that the library indexes the file once. |
| [#24](https://git.hemmalab.se/scuttle/pichouse/issues/24) | Save a custom thumbnail position. Update the cache. Preserve the choice across restarts. Support the automatic thumbnail again. |
| [#28](https://git.hemmalab.se/scuttle/pichouse/issues/28) | Offer resume per profile. Clear completed positions. Handle file replacement and invalid times. |
| [#31](https://git.hemmalab.se/scuttle/pichouse/issues/31) | Add virtual album rules for media type, duration, resolution and codec. Preserve existing albums. Test missing metadata and tag combinations. |

### Combined test procedure

Use a writable test folder with an MP4, an MKV, a rotated video and a photo. Use a separate profile for replacement tests.
The user also tests large videos on a NAS with Sway, Wayland and a Radeon RX 7900 XTX.

1. Move the pointer along the timeline during playback. Check that audio continues. Drag the slider. Check that playback seeks when you release it.
2. Pause a rotated video. Select **Save frame** twice. Check both PNG files beside the video. Check orientation, source dimensions and one library row per file.
3. Select **Set thumbnail**. Check the grid and New Files. Restart the app. Clear the video cache. Check the same thumbnail. Select **Auto thumbnail**.
4. Close a video after several seconds. Open it again. Test **Resume at** and **Start from beginning**. Play to the end. Check that the prompt disappears.
5. Check a second profile. Replace a test video with a different size. Run **Full Library Check**. Check that the old positions do not apply.
6. Combine video rules with a tag in **Edit Rules**. Check inclusive limits, rotated resolution, missing metadata and an existing album.

`src/ui/viewer_video/preview.rs` owns the silent preview worker. Only slider release sends a seek during a drag.
`src/ui/viewer_video/actions.rs` uses the displayed timestamp. The viewer can reduce the frame size. `playback/src/extract.rs` decodes the selected frame again.
The profile stores both choices in `video_positions`. The poster worker checks the selected timestamp before it reuses a JPEG.
The tests compare decoded pixels at three positions. Set `PICHOUSE_VIEWER_CLIP` to an eight-second H.264 clip with changing frames.
Use `cargo test --release --locked --manifest-path playback/Cargo.toml selected_source_frame -- --ignored --nocapture`.
Use the two viewer test commands below with an eight-second clip at 25 fps. Both commands also test the poster worker.

### Milestone 3 results

The default build uses Alhazen. Only `playback/` imports the engine. The scanner and database still use the metadata interface and system `ffprobe`.
The default engine can use VA-API or an external FFmpeg process. Linux audio uses the default device through the engine.
The viewer still copies BGRA pixels into GPUI images. A blocked NAS open can delay the next open on the worker.

- #17: Commit `0ac9504` added playback. FFmpeg showed the same unexpected opening frames in the source videos.
  Commit `5b3b4a3` removed the diagnostics and restored the loading message.
- #21: Commit `9f8fd95` enables audio. The simulated test below passed with 4,174 samples and a change in mean offset of 0.00 ms.
  A faster test consumed 10 ms of samples every 2 ms. It failed with a peak offset of 1.11 s. The normal callback interval passed.
  A silent MKV and playback without an ALSA device passed. The user reported no synchronization problems.
- #26: Commit `0c720a9` adds the controls. The worker passed three paused seeks, resume, playback end and replay.
  See README.md for the controls and shortcuts.
- #29: Commit `2cad734` added the substitute backend and `-v` measurements. The release suite passed 186 tests and skipped 11.
  The playback suite passed four standard tests. The standalone client passed five tests.

### Target measurements for #29

The user tested on a Radeon RX 7900 XTX with Sway and Wayland. All nine file IDs used VA-API with audio active.
The engine reported zero dropped frames. The viewer reported zero pending image replacements.
The 27 seeks took 32.5 to 129.9 ms. The median was 92.3 ms. The mean was 83.3 ms.
Most CPU samples ranged from 65.9% to 77.8% of one core. Repeated seeks used 105.1% to 106.5%. One sample reached 176.5%.
Resident memory ranged from 403.6 to 911.4 MiB. Both samples during repeated seeks showed 424.9 MiB.
The trace omitted container formats. It measured time to frame preparation. It did not measure compositor presentation or physical audio drift.

### Local measurements for #29

The worker test used the same 15 s H.264 stream in both containers. The source was 1280 × 720 at 30 fps.
The output limit was 640 × 360. The engine used `ffmpeg-cli` without audio. The test did not display frames.
CPU use and resident memory refer to the test process at the end of uninterrupted playback. They exclude the external decoder.
Seek times cover four requests in a separate test. They end when the worker prepares a frame.

| File | Frames | Engine drops | Pending replacements | CPU | RSS | Seek range |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| MP4 | 450 | 0 | 0 | 19.2% | 52.5 MiB | 235.0–283.4 ms |
| MKV | 450 | 0 | 0 | 18.8% | 50.9 MiB | 205.2–228.7 ms |

### Repeat the backend tests

Use a short seekable H.264 clip of at least four seconds. Set `PICHOUSE_VIEWER_CLIP` and `PICHOUSE_POSTER_CLIP` to its absolute path.
The tests copy the clip to temporary folders. Use a local fixture. Set `RUST_LOG=pichouse::viewer_video=info` for measurements.

```sh
cargo test --release --locked --bin pichouse video -- --include-ignored --nocapture --test-threads=1
cargo test --release --locked --no-default-features --features pichouse-playback/test-backend --bin pichouse video -- --include-ignored --nocapture --test-threads=1
```

All 10 tests passed with each real container and with the substitute. The substitute emits 40 small synthetic frames per file.
Cargo excluded `alhazen-core` from the substitute build. The same viewer and poster workers ran without source changes.
The metadata tests still need `ffprobe`. Do not distribute the substitute build.

### Audio tests for #21

The viewer uses the default output. The playback adapter selects the audio clock when output is available.
The test uses 44.1 kHz mono AAC and a simulated 48 kHz stereo device. It consumes 10 ms of audio per callback.
It checks pause, resume and a seek from a tone to silence. It compares the first and last 250 offsets after the seek interval.
Use this command in a temporary directory:

```sh
ffmpeg -f lavfi -i 'testsrc2=size=160x90:rate=25:duration=180' -f lavfi -i 'sine=frequency=440:sample_rate=44100:duration=180' -af "volume=enable='between(t,8,11)':volume=0" -c:v libx264 -preset ultrafast -g 25 -bf 0 -c:a aac -ac 1 sync.mp4
```

Set `PICHOUSE_SYNC_CLIP` to the absolute path of `sync.mp4`. Run this command in the repository:

    cargo test --release --locked --manifest-path playback/Cargo.toml audio_clock -- --ignored --nocapture

On a machine without an audio device, repeat the command with `unavailable_output` instead of `audio_clock`.
Check audible synchronization separately on the target machine.

### Viewer integration

- `GridEvent::Open` and `NewFilesEvent::Open` in `src/ui/root.rs` pass the mixed list to the viewer.
  Review `play_slideshow` separately. Preserve the photo-only slideshow unless the user requests a change.
- Review `src/ui/viewer.rs`. Keep videos outside image decoding, edits, rotation and face processing. Preserve the existing photo shortcuts.
  Check the current file, index and properties when navigation changes the media type.
- Read `playback/src/lib.rs` and the existing client in `alhazen-test/`. The engine already controls timing, buffering and audio.
  Open playback on a worker. `Playback::poll` returns a due BGRA frame. Check rotation handling before you apply any transform.
  Release replaced GPUI images. Avoid waits on the UI thread when a file on the NAS opens or closes.
- Discuss the design with the user before edits. Update Gitea after tests and user feedback.
  Test rapid navigation and closure during loading. Check that stale frames cannot replace a later photo or video.

### Milestone 2 results

| Issue | Commit | Result |
| --- | --- | --- |
| #18 | `f779f2f` | The user confirmed MP4 and MKV discovery. |
| #22 | `bc050c1`, `dac8e8a` | The user confirmed thumbnails after the fix for repeated cancellations in a stationary grid. |
| #25 | `4534d79` | The user confirmed that the build with badges and media filters works. |
| #30 | `75dc682` | The user confirmed the local build after the mixed selection and date fixes. |

The user requested closure. Gitea shows [Milestone 2](https://git.hemmalab.se/scuttle/pichouse/milestone/41) and all four issues as closed.
CI set `main` to 0.3.44 in `f0848b3`.
The user did not report separate scrolling measurements. The build machine has no display. The user tests on Sway and Wayland.
The last milestone 2 binary is `target/pichouse-video-30-linux-amd64` (0.3.43). Preserve it for the user.
The standard release suite passed 182 tests and skipped nine. Both video database tests passed with local clips.
The thumbnail worker returned no frame for the rotated MPEG-4 Part 2 test clip. The H.264 version passed all three worker tests.
Both clips had the same dimensions, rotation and duration. Use H.264 for the cache test. Issue #22 records both results.

### Milestone 2 review

- #18: The migration, discovery and metadata tests passed. The user confirmed discovery.
- #22: The user confirmed thumbnails. The build machine has no display.
- #25: The filter and badge tests passed. The user confirmed the build.
- #30: Tests cover mixed albums, manual tags, search, pins, exclusions, date rules and photo-only queries.
  A video without a capture date uses its file modification date for virtual album rules. A video without either date matches neither limit.
  The AI command uses the first selected photo in view order. The tag dialog sends only photos with hashes to PTR.
  Keep videos outside image AI, both face scanners and perceptual duplicate comparisons.

### CI/CD only

Use Gitea Actions for builds and tests. Do not compile locally. The commands in this document are references for CI.
Preserve earlier binaries. Give the user a short test procedure for the rolling release.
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

Milestone 4 includes custom posters and timeline previews. Defer video AI and video duplicate detection. Keep both test applications.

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
- Use the rolling release for user tests. Do not build locally.
