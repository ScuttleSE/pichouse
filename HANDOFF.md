# Handoff

## Current task: local video support, 22 December 2026

Start with [Video milestone 2](https://git.hemmalab.se/scuttle/pichouse/milestone/41).
The user wants photos and videos in the same library. Most videos are MP4 or MKV files.
The user selected Alhazen and approved a separate video thumbnail database. This handoff contains no implementation of milestone 2.

Read `AGENTS.md` and `GPUI_PORT.md` first. Check `git status -sb` before you edit files.
Tell the user which files you plan to change and why. Wait for agreement as `AGENTS.md` requires.

### Protect the working tree

- Work on `main`. Commit `6167a42` introduced the playback interface. CI subsequently changed the package version.
- This checkout has unfinished local shader edits in `video-test/Cargo.toml`, `video-test/src/{main,oxide,ui}.rs` and `video-test/src/oxide/va.rs`.
  It also has untracked `video-test/src/shader.rs` and `video-test/src/shader/` files. Other checkouts may lack these edits.
- The user paused that OxideAV experiment. Preserve the files. Do not stage, discard, finish or remove them during library integration.
  Stage only the files for the current task. The tracked CI workflow still builds `video-test` with `--locked`.
  The local experimental manifest may differ from its lockfile. Use a clean checkout for that CI check if necessary.

### What works today

- `playback/` contains `pichouse-playback`. The root Pichouse application does not yet depend on it.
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
- The shared API lacks a metadata probe and a dedicated poster extraction operation. Extend the interface as needed.
  Keep Alhazen types out of the scanner, database, cache and UI. Avoid a second playback engine in Pichouse.

### Approved video thumbnail design

- Use **one `video-thumbs.db` per profile**, under `db::data_dir()`. Open it lazily.
  Keep `thumbs-<N>.db`, face caches and Immich caches independent. Keep video metadata in `library.db`.
- Generate a poster on demand. Apply display rotation once. Fit the frame within **640 × 640 pixels** and preserve its aspect ratio.
  Reuse the same cached image at every grid size. Use the display renderer to scale it.
- Use the existing content hash plus a frame identifier. Reserve a stable identifier for the automatic poster.
  Store the actual timestamp separately if needed. A cache hit must not require opening the video.
- Use a dedicated background worker with bounded concurrency. Give visible items priority. Avoid duplicate jobs for the same key.
  Keep playback audio off during poster extraction. Stop stale work and reject stale results after file changes or profile switches.
- Provide separate video cache statistics and cleanup. Clearing this cache must preserve photos, video metadata, albums and tags.
  Keep the UI responsive if a file is missing, unreadable or unsupported. Show a placeholder and avoid repeated retries on every repaint.

### Work order and implementation notes

1. **[#18](https://git.hemmalab.se/scuttle/pichouse/issues/18) — Index local videos and store metadata.**
   Start here. The proposed schema adds a media type to `photos` with an image default for existing rows.
   Use a separate `video_metadata` table keyed by photo ID. Store duration, dimensions, rotation, frame rate and codecs when available.
   Keep unknown values distinct from zero. Choose explicit units. Preserve existing IDs, memberships and settings.
   Inspect `src/model.rs`, `src/db/schema.sql`, `src/db/library.rs` (`migrate`, `map_photo`, `photos_content_changed`) and shared query columns.
   Verify migrations on existing databases. `CREATE TRIGGER IF NOT EXISTS` leaves an old trigger unchanged.

   Inspect `src/scan.rs` (`is_image`, `structure_photo`, `enrich_file_with_image`) and `src/reconcile.rs` (`plan_dir`, `dir_has_images`, `reconcile_one_dir`).
   Separate media discovery from image decoding. Cover initial scans, watcher events, later checks and folders containing only videos.
   `scan_dirs` caches directory mtimes. Arrange one discovery pass for previously scanned folders when enabling videos.
   Do not mark videos missing merely because scanning is disabled. Invalidate stale metadata and cache associations when content changes.

   `scan::hash_file` streams the entire file. Large videos may reside on a NAS. Avoid whole-file reads on the UI thread.
   Do not read an entire movie into memory. Reuse valid hashes. Define how to handle pending hashes before writing cache entries.
   Guard photo-only operations as soon as video rows can reach them.

2. **[#22](https://git.hemmalab.se/scuttle/pichouse/issues/22) — Implement the separate cache described above.**
   Inspect `src/db/thumbs.rs` (`Thumbs::open_at`, `get`, `put`, `clear`), `src/thumb.rs` and `src/ui/thumbs.rs` (`Request`, `pump`, `load`).
   Reuse SQLite and JPEG helpers where practical. Keep video extraction out of the photo generator and its worker queue.
   A possible cache key is `(content_hash, frame_id, recipe_version)`. JPEG and the version field are suggestions.
   Define a deterministic poster position and a fallback for short clips. Use a bounded wait after seeking.
   Test extraction independently of the playback window. The existing player tests do not verify poster generation.

3. **[#25](https://git.hemmalab.se/scuttle/pichouse/issues/25) — Add grid badges and filters.**
   Show a play icon and duration. Handle unknown duration. Combine All, Photos and Videos with album selection and search.
   Check both `src/ui/grid.rs` and `src/ui/newfiles.rs`. Preserve the dark GPUI theme.

4. **[#30](https://git.hemmalab.se/scuttle/pichouse/issues/30) — Verify mixed library operations.**
   Check normal albums, manual tags, search, applicable virtual album rules and mixed selections.
   Exclude videos from image edits, image AI, both face scanners and perceptual image comparisons. Check background queries as well as menus.

Defer the embedded GPUI viewer to [milestone 3](https://git.hemmalab.se/scuttle/pichouse/milestone/39).
Defer custom posters, timeline previews, video AI and video duplicate detection. Do not remove either test app in this phase.

### Open decisions and acceptance checks

- **Unresolved:** Should video discovery default to enabled or disabled? Automatic discovery with a Settings switch was a recommendation.
  The user approved the cache design. Confirm the scanning default before changing existing profiles.
- Verify build dependencies before adding the playback dependency to the root crate. The standalone Linux build needs NASM and ALSA development files.
  The previous build used a temporary NASM installation. Check the local machine and CI runner separately.
- Use temporary profiles and database copies. Test migration twice, unchanged directories, mixed folders, missing files, replacement and return.
  Test a portrait clip, a short clip, a silent clip, a corrupt file and an unsupported codec.
- Verify that a second view and a grid size change cause no additional extraction. Check profile isolation and independent cache cleanup.
  Measure responsiveness and worker limits. Use a substitute backend to count opens and seeks. Test on the user's machine with real clips.
- Run relevant tests and a release build. The root Cargo commands do not cover the standalone packages.
  Use `cargo test --release --manifest-path playback/Cargo.toml` and `cargo test --release --locked --manifest-path alhazen-test/Cargo.toml` for playback changes.
  Use `alhazen-test/target/release/alhazen-test --stats` for manual playback checks.
- Gitea milestone 2 issues remain open. #23 is closed. #16, #19, #27 and #29 remain open.
  The playback selection is complete. Some original issue descriptions still refer to OxideAV or per-size photo caches.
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

## Next steps

1. Fix the bugs that the user reports.
2. Do the open items in `GPUI_PORT.md`.

## Open questions

- "Show source folder" showed an empty grid one time. The user said to
  ignore it for now.

## Working rules for this user

- Read `AGENTS.md`. Write in ASD-STE100 Strict.
- Tell the user the plan before you change files.
- Get data before a fix. When a cause is not clear, ask one question.
- Commit and push after each change.
- Run `rm -rf target/debug/incremental` after a test cycle.
