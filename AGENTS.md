# AGENTS.md

## RULE ZERO — THE MOST IMPORTANT RULE

Do not speculate in a loop. Do not run in circles.

- When the cause of a problem is not clear after a couple of file reads, STOP.
- Ask the user one targeted question. Wait for the answer.
- Do not chain guesses. Do not say "let me check one more thing" again and again.
- The moment you loop, hypothesize, or repeat searches without a clear answer, STOP. This is not conditional on you noticing. Do not loop in the first place.
- This rule is hard. There is NO way around it. You may only continue past a loop by asking the user first.
- Breaking this rule is the worst failure. It wastes the user's time and tokens.

---

## RULE ZERO-0 — TELL THE USER BEFORE YOU START WORK

Do not start work on your own. Tell the user first.

- Before you change a file, tell the user what you will change and why.
- Wait for the user to agree. Then start.
- When the user gives you data, report what the data shows. Then stop.
- A plan that the user accepted earlier does not let you start the work.
  Tell the user that you will start now, and wait.
- This rule is hard. Breaking it is as bad as breaking RULE ZERO.

---

## RULE ZERO-A — ALL COMMUNICATION USES ASD-STE100 STRICT

Write all text in Simplified Technical English (ASD-STE100), Strict mode.

- This rule covers every text you write. It covers your chat answers to the
  user. It covers commit messages. It covers README.md, HANDOFF.md, ROADMAP.md,
  and all other documents. It covers code comments.
- Load the `asd-ste100` skill at the start of each session. Apply Strict mode.
- Use short sentences. Use active voice. Use one instruction per sentence. Give
  each word one meaning.
- Keep sentences to 20 words or fewer for instructions. Keep sentences to 25
  words or fewer for descriptions.
- Do not use semicolons. Do not use phrasal verbs. Do not use marketing words.
- Keep a hedge as a hedge. Do not change "may fail" into "fails".

---

## RULE ZERO-B — ANSWER FIRST, DO NOT VOMIT TEXT

Give the short answer first. Stop. Do not write a wall of text.

- When you ask the user to do a task, write only the task. Then wait.
- Do not add a plan, a hypothesis, or a "what I am looking for" section to a
  request for action. Wait for the result first.
- Do not restate the plan after each step. The user reads the plan once.
- Keep each reply short. Add detail only when the user asks for it.

---

## RULE ZERO-C — DIAGNOSE WITH DATA, NOT ASSUMPTIONS

Find the true cause before you claim a cause.

- Do not blame or clear a change without evidence. Get a measurement first.
- Do not assume the user's environment. The user runs the binary on a
  different machine. Local disk state, tools, and timing do not transfer.
- Trust the trace over the theory. When strace or gdb data conflicts with your
  code reading, the data wins.
- A "window did not appear" symptom means the main thread blocks. Find the
  main-thread stall (the futex or syscall gap), not a background worker.
- Confirm the fix solves the measured problem. Do not stop at "it builds".

---

## RULE ONE — ALWAYS COMMIT AND PUSH

After completing any change, commit and push all changes. Do not leave work uncommitted. Pushing triggers CI.

---

## RULE TWO — HAND OFF BEFORE THE CONTEXT IS TOO LARGE

When the context becomes too large, write a handoff document for a new context.

- Write the document for an agent that starts with no memory of this session.
- Put in the document the current task, the state of the work, the next steps, and the open questions.
- Combine the handoff with a technical AGENTS.md.
- Write the technical AGENTS.md in Simplified Technical English (ASD-STE100), Strict mode.
- Use short sentences. Use active voice. Use one instruction per sentence. Give each word one meaning.
- Commit and push the handoff (see RULE ONE).

---

## RULE THREE — VERSIONING

The version format is major.minor.build. The series starts at 0.0.0.

- Store the version in `Cargo.toml` as the `[package] version`.
  `src/version.rs` mirrors it at build time with `env!("CARGO_PKG_VERSION")`.
- CI increases the build number by 1 on each push to `main`.
- A documentation-only push does not increase the build number. A push is
  documentation-only when it changes markdown (`*.md`) files only. CI skips the
  version bump, the build, and the release for such a push.
- CI commits the new version back with `[skip ci]` in the message.
- Do not increase the build number by hand.
- CI keeps one rolling pre-release from the latest `main` build. CI mirrors it
  to GitHub (`ScuttleSE/pichouse`) too, under the `rolling` tag.

### Named release

A named release is a permanent release on the release page. It also mirrors the
code and the release to GitHub (`ScuttleSE/pichouse`).

- The user asks for a named release and gives the exact version `X.Y.Z`.
- Run `.gitea/workflows/release.yaml` manually from the Gitea Actions UI:
  Actions -> Named release -> Run workflow -> enter `X.Y.Z` -> Run.
- Do not `git tag`/`git push` a version tag. The workflow tags the release
  itself. A tag-push trigger existed before but stopped creating any Actions
  run at all (a server-side bug, unresolved — see the note at the top of
  `release.yaml`), so `workflow_dispatch` is the only reliable path.
- The workflow writes `X.Y.Z` into `Cargo.toml` on `main`. It commits the change
  back with `[skip ci]`.
- The workflow builds, tests, and publishes a Gitea release with the binary.
- The workflow pushes the full commit history and the tag to GitHub. The
  rewrite removes `.gitea/` from every commit. So the commit hashes on
  GitHub differ from the hashes on Gitea. It publishes a GitHub release
  with the binary.
- The GitHub push needs a `GH_TOKEN` secret in the Gitea repo settings. The
  token is a GitHub PAT with `contents: write` on `ScuttleSE/pichouse`.
- Do not run a named release without the user's request.

---

## RULE FOUR — USE CI/CD ONLY

- Do not build or compile tests locally. Use Gitea Actions for builds and tests.
- Treat Cargo commands in project documents as reference commands for CI.
- Preserve existing binaries. Do not create local test binaries.
- Give the user a short test procedure for the rolling release.
- Report CI results only after you verify them.

---

## Project

**pichouse** — a Picasa-like photo library GUI application for Linux, written in Rust.

- Add one or more Library folders; they are scanned into a local SQLite database.
- Browsing the library reflects the cached DB state by default.
- Thumbnails are generated on first view and cached in per-size SQLite DBs.
- UI layout mimics Picasa 3, with modern styling.

## Tech stack

- **Language:** Rust (2021 edition, binary crate `pichouse`)
- **GUI:** GPUI 0.3 and gpui-component through the `gpui-kit` crate. The UI
  is in `src/ui/`. Read `GPUI_PORT.md` for the conventions and the pitfalls.
  The build needs Rust 1.100 or later. The GTK UI is removed.
- **DB:** `rusqlite` with the `bundled` feature (bundled SQLite includes FTS5).
  Two files: `library.db` (metadata) and per-size `thumbs-<N>.db` (thumbnail
  blobs), stored in `~/.local/share/pichouse/`.
- **Profiles:** `--profile NAME` (parsed in `src/ui/main.rs`) calls
  `db::set_profile`. `db::data_dir` gives the profile folder
  (`<shared>/profiles/NAME`). `db::shared_dir` gives the base folder. Use
  `shared_dir` for downloads that all profiles share (runtime, models,
  `ptr.db`). Use `data_dir` for all other data.
- **Images:** `image` (decode/encode) + `fast_image_resize` (Catmull-Rom resize).
- **EXIF:** `kamadak-exif`
- **AI tagging:** `reqwest` (blocking, rustls-tls) + `serde` (Ollama HTTP client).
- **Hashing:** `sha2` (content hash used as the thumbnail cache key).

## System prerequisites (Debian 13; also required on the Gitea runner)

    sudo apt-get update && sudo apt-get install -y gcc pkg-config libxkbcommon-x11-dev libxkbcommon-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev nasm libasound2-dev

The build needs Rust 1.100 or later. At run time, the binary needs a Vulkan
driver and a Wayland or X11 session.

### ONNX Runtime (facial recognition)

The face feature uses `ort` with the `load-dynamic` feature. It loads
`libonnxruntime.so` at run time. The library is not built into the binary. The
library is not committed. The build and CI do not need it.

Face detection is off by default. The first time the user turns it on, pichouse
downloads ONNX Runtime 1.22.0 from the official Microsoft release into the data
folder (`~/.local/share/pichouse/runtime/`), with a verified SHA-256. It then
loads the library from there. See `src/face/runtime.rs`. The URL and the hash
are constants in that file.

## Build / run / test

For video work, read `HANDOFF.md` before implementation. Video milestones 1 to 5 are complete.
For AVI, WMV, MPG, MPEG and FLV, use `playback/src/alhazen/legacy.rs` and `legacy.c`.
FFmpeg reads the container and decodes packets. Alhazen 0.9.1 controls playback through `Player::open_with_demuxer`.
Check that interface before an Alhazen update. Keep signed packet timestamps for frame reordering.
Use `KEY_VIDEO_FORMATS_V3` for the migration. Try Alhazen first for existing formats.
Retry only container errors at open with the FFmpeg libraries. Respect `disable_external_decoders`.
Use `metadata::LOCAL_FORMATS` for FFmpeg playback, metadata and full checks. Keep the protocol list limited to local files.
The build needs the FFmpeg development headers. Gitea can extract the Debian packages without sudo.
CI sets `PICHOUSE_FFMPEG_ROOT` for the FFmpeg 8 and 9 headers and test libraries. Debian 13 supplies FFmpeg 7.
Keep version-specific structures in `legacy.c`. Use `adapter.h` and `dispatch.c` for the shared interface.
Test each library set in a separate process. The first successful load selects the adapter for all workers.
Use `scan::video_candidate` for files on disk. Use `scan::is_video` for names in the database.
Gitea runs `.gitea/test-video-formats.sh` with FFmpeg and ffprobe. Keep the metadata format list in `playback/src/metadata.rs` consistent with discovery.
Keep preview requests separate from active playback seeks.
Preserve the unfinished OxideAV experiment in `video-test/`. Never stage those local changes.
Keep the playback engine inside `playback/`. Use `Photo.is_video` for photo-only actions. Videos can have an empty hash after metadata extraction.

### DB benchmarks

`src/db/bench.rs` is an ignored test. It times the slow queries against a
copy of a real `library.db`. It changes the file, so use a copy only. The
copy `library-copy.db` in the repo root is not committed (`*.db` is ignored).

    PICHOUSE_BENCH_DB=library-copy.db cargo test --release bench_ -- --ignored --nocapture --test-threads=1

Set `PICHOUSE_BENCH_ONLY=<prefix>` to run only the items with that name
prefix, for example `H1` or `M5`. The harness adds fake persons, faces, and
virtual albums when these tables are empty.

## Layout

    src/main.rs          entry point
    src/version.rs       Version constant (mirrors Cargo.toml, read by CI)
    src/model.rs         shared types
    src/db/              SQLite schema + access (library.db, thumbs-<N>.db,
                         immich-thumbs-<server_id>.db, face-thumbs.db);
                         includes virtual_albums.rs (virtual album CRUD,
                         membership, and rule evaluation), immich_thumbs.rs
                         (per-server Immich thumbnail cache), faces.rs (persons,
                         faces, face-scan state, clustering helpers),
                          face_thumbs.rs (face-crop cache), style_faces.rs
                           (characters, stylised faces, style-face-scan state,
                           HDBSCAN clustering helpers, group/photo management,
                           and the photos.skip_face_scan flag), style_face_thumbs.rs
                          (stylised face-crop cache), edits.rs
                          (non-destructive per-photo edits), presets.rs
                          (levels presets), videos.rs (video metadata)
                          and duplicates.rs (duplicate-finder
                          queries: in-scope photos, phash backfill, hard delete)
    src/scan.rs          filesystem scanner (Phase 1 structure walk + Phase 2
                         per-file enrich helper; also computes the dHash)
    src/phash.rs         perceptual hash (64-bit dHash) for the duplicate finder
    src/dedup.rs         duplicate finder engine (exact + near grouping, ranking)
    src/reconcile.rs     library freshness: diff disk against the DB per folder
    src/thumb.rs         thumbnail generation + cache (applies edits at render)
    src/edit.rs          non-destructive edit pipeline (flip, straighten, crop,
                         levels, brightness/contrast) + auto-levels
    src/ai/              local AI tagging backend (Ollama HTTP client, tagger)
    src/face/            local facial recognition (ort/ONNX Runtime): config,
                         runtime (library download+init), models (catalog+
                         download), detector (YuNet), embedder (SFace), cluster
    src/styleface/       stylised face recognition for anime/cartoon/furry art
                         (shares src/face/runtime): config, models (catalog+
                         download), detector (anime YOLOv8n), embedder (CCIP
                         CaFormer), cluster (HDBSCAN crate)
    src/ptr/             optional local copy of the Hydrus PTR (client,
                         update parser, ptr.db schema, sync loop). See
                         lookup.rs (read-only tag lookup), place.rs
                         (filesystem checks, move of ptr.db). See PTR_PLAN.md.
    src/bin/ptr-sync.rs  CLI for the initial PTR sync (shares src/ptr/)
    HANDOFF.md           Latest verified release, sidebar tests, next session instructions and video history.
    playback/            Shared playback interface. Keep engine types and dependencies inside this crate.
                         The library uses the metadata and poster interfaces.
                         The metadata worker needs ffprobe at run time.
                         Only its Alhazen adapter imports alhazen_core. It owns VA-API and FFmpeg selection.
    src/db/video_thumbs.rs  One video-thumbs.db per profile. Use the library ID, size and modification time.
    src/ui/video_thumbs.rs  One worker serves the grid and New Files. Keep videos outside the photo queue.
    src/ui/viewer_video.rs  One worker owns playback. Each video has a separate GPUI entity and one pending frame.
                            Close the frame channel on navigation. Release replaced images with cx.drop_image.
    src/ui/viewer_video/controls.rs  Keep only the latest pending seek. Check the seek generation before display.
    src/ui/viewer_video/preview.rs   One worker owns a separate silent player. Keep one pending request and 32 images per video.
                                    Close the reply channel on navigation. Release images on eviction and exit.
    playback/src/extract.rs         Use frame_at for approximate previews. Never pass the active player to frame_at.
                                    Use selected_frame for PNG files and custom thumbnails. It opens a separate silent player.
    src/ui/viewer_video/actions.rs   Use the displayed frame timestamp for PNG files and thumbnails. Save history on the playback worker.
    src/db/video_thumbs.rs           Keep the selected position in microseconds and the resume position in milliseconds in library.db.
                                    The JPEG cache checks requested_us separately from the actual frame time.
    src/ui/vrules.rs                 Enter seconds in the editor. Store duration limits in milliseconds. Match resolution after rotation.
    src/ui/viewer_video/stats.rs     Use -v for process and playback measurements. See HANDOFF.md for the limits.
    playback/src/substitute.rs       Test backend only. Use the command in HANDOFF.md. Keep the default engine for releases.
    src/ui/viewer.rs        Keep videos outside photo preloading, edits, face overlays and slideshows.
    src/db/virtual_albums.rs  Use the file modification date when a video has no capture date.
                              Keep the date rules for photos unchanged.
    src/ui/properties.rs    Keep the full selection for manual tags. Use selected_image for the single-photo AI command.
    src/ui/grid.rs          PosterViewport submits video requests. Do not submit them in render_rows.
                            Grid and New Files use the same media filter and tag search results.
    alhazen-test/        Standalone playback client. Build it with NASM and ALSA development files.
                         Use cargo test --release --locked --manifest-path alhazen-test/Cargo.toml.
    video-test/          Separate OxideAV test app. Keep decoder dependencies in this package.
                         Use cargo test --release --locked --manifest-path video-test/Cargo.toml.
                         Keep this experiment outside the rolling workflow.
    src/immich/          Immich server integration (blocking HTTP client)
    src/ui/              GPUI UI. main.rs is the entry point. root.rs owns the
                         layout. See GPUI_PORT.md for the file list.
    .gitea/workflows/    CI (build/test/release on push to main)

## Architecture patterns

Note: parts of this section came from the GTK UI. The GPUI files in
`src/ui/` keep the same names (`grid.rs`, `sidebar.rs`, `facesview.rs`, and so
on). Where a GTK type is named (`AppState`, `GtkBox`, `TreeListModel`,
`glib` channels), read `GPUI_PORT.md` for the GPUI form. The setting keys are
in `src/prefs.rs`.

Read this section before you explore the code. It gives the reusable patterns
and the file and name anchors. It does not give line numbers. Line numbers
change. Names do not. Use grep to find a name.

### Settings

The application has no config file. Settings are key/value rows in the
`settings` table in `library.db`. Read a setting with `Library::get_setting`.
Write a setting with `Library::set_setting`. The setting key names are string
constants in `src/prefs.rs`.

The application loads the AI config once at startup in `prefs::load_ai_config`.
`AppState` holds the config in a `RefCell`.

The settings dialog is a `Stack` with a `StackSidebar`. Each pane is a function
that returns a `GtkBox`. Panes register in `src/ui/settings.rs` with
`stack.add_titled`. A pane writes the in-memory `RefCell` and the DB setting on
each widget change. The dialog has no Save button.

To add a settings pane, write a new pane function and add one `stack.add_titled`
line in `src/ui/settings.rs`.

### DB schema and migration

The schema is `src/db/schema.sql`. Every table uses
`CREATE TABLE IF NOT EXISTS`. There is no schema version table.

`Library::open_at` runs the schema, then runs `migrate`. `migrate` is in
`src/db/library.rs`. `migrate` is idempotent. `migrate` adds columns only. It
reads `PRAGMA table_info` and adds a missing column with
`ALTER TABLE ... ADD COLUMN`.

To add a table, add a `CREATE TABLE IF NOT EXISTS` block to `schema.sql`.
To add a column to an existing table, add the column to `migrate`.

The `PHOTO_COLS` constant and the `map_photo` row-mapper are shared across the
query files.

### Sidebar sections

The GPUI root saves `sidebar.width` per profile when the user releases the divider.
Use `Library::sidebar_folders` for the sidebar. Keep unassigned folders with no present files outside New folders.
Keep folders first in `photos_under_dir` and the pending photo count. SQLite must check paths before it reads photos.
Use `any_pending_enrichment_in` while a face scan waits for thumbnails. Load the sorted IDs only for the initial queue.
Create the character group index after the migration adds `ignored`.
`src/ui/sidebar_nftree.rs` builds the album labels. Keep disk paths in node IDs and drag operations.
`src/ui/sidebar/selection.rs` keeps the visible selection and range anchor. Keep virtual albums separate from local albums and folders.
Use the selected top-level nodes for moves. Reject the entire move if the destination is inside a selected album.
For album creation, use every selected folder. Create the albums and change membership in one database transaction.

`src/ui/sidebar/folder_albums.rs` handles the folder menu and the shared name dialog.
`Library::create_albums_for_folders` checks each folder ID and its original album ID. Zero means unassigned.
Separate albums use each folder name and original parent. A shared album uses the nearest common parent or the top level.
Keep these changes in `library.db`. Album deletion also preserves files on disk.

The GPUI sidebar is in `src/ui/sidebar.rs`. `Sidebar::reload` reads the database into `TreeData`.
`Sidebar::rebuild` creates the visible `Row` list and removes hidden items from the selection.
`Key::id` and `Key::parse` convert between keys and stored IDs. The `sidebar_expanded` setting stores expansion state.

**New Files** and **Missing Files** have no children. `rebuild` adds each row when its count exceeds zero.
**Problem Files** uses `Source::Problems` and `src/db/problems.rs`. Count each present file once in the parent row.
Keep errors separate by category and check level. Only a full check can clear a full stream error.
`src/media_check.rs` checks files in batches. `playback/src/verify.rs` samples the viewer decoder and controls the full FFmpeg check.
Keep media checks separate from the library check in `src/reconcile.rs`. Do not modify source files during checks.
**Missing Files** lists files with `missing = 1`. **Clear Missing Files…** calls `delete_missing_photos`.
After cleanup, `Sidebar::offer_remove_empty` offers to remove empty albums and missing folders. Settings also has **Remove Empty Albums…**.
`Library::empty_albums` in `src/db/albums.rs` selects "emptied" albums
(folders but no photos) and "never filled" albums (no folders). A parent goes
only when all of its sub-albums go.
The same dialog removes folder rows with no present photos whose path is
gone from disk (`Library::empty_gone_folders`). A moved folder leaves such a
row under its old album. `delete_empty_albums_and_folders` does both.

A right-click on "New Files" offers "Clear New Files…". It writes the
current time to the setting `newfiles.cleared_at`
(`Library::clear_new_files`). A photo is new only when its `added_at` is
later than that time.

`src/ui/nftree.rs` groups unassigned folders under **New folders**. Directories without folder rows use `nfdir:<path>`.
The chain stops at a filed folder, an ancestor of a filed folder or a library root. Each group uses a `nfparent:<path>` header.
If filed children disagree about the album path, the header shows the location relative to the library root.
`Sidebar::move_nodes` processes each child of a dropped header separately. `sidebar_albumtree::file_subtree_under_album` preserves nesting.

To add a section, do these steps:
1. Add the keys and their stored IDs.
2. Add data fields to `TreeData`. Fill them in `reload`.
3. Add visible rows in `rebuild`. Use `push_valbums` as a tree example.
4. Check `row_icon`, `click`, `row_menu` and `render_rows`. Add selection and drag behavior where applicable.

### Squashed albums

- `albums.squashed` (1 or 0) marks a squashed album. `migrate` adds the
  column. `Library::set_album_squashed` writes it.
- `Sidebar::push_albums` hides the children of a squashed album.
- A click selects `Source::SquashedAlbum`. `Library::photos_in_album_tree` reads the album and its descendants.
- A click on a normal album does not change the grid.

### Grid entry points

Use `src/ui/grid_sort.rs` for photo order. Apply the order on the grid worker before filtering.
Use `grid.sort_order` for the profile default. Append the source type and ID for individual preferences.
Use one photo order for unidentified people and another for unidentified characters. Do not save cluster IDs.
Keep group order separate from photo order.
Keep library commands, tagging, viewing and Stash commands in separate sections of `Root::tools_menu`.

The grid is in `src/ui/grid.rs`. The `Grid` holds a `Source` enum. The variants
are `Folder`, `RawDir`, `VirtualAlbum`, and `None`.

The loaders are `show_folder`, `show_virtual_album`, and `show_photos`.
`show_photos` shows an ad-hoc list of photos. `show_photos` has no re-queryable
source. `show_photos` is the simplest entry point for a remote photo set.

`AppState::show_virtual_album` in `src/ui/state.rs` is the wiring template. It
sets the current view, calls the grid loader, and updates the status bar.

The grid thumbnail is a `ThumbPic` (`src/ui/thumbpic.rs`). It crops the photo
to fill the square cell and shows the whole photo on mouseover. The crop moves
so a focus face stays visible. It does not zoom more than the cell needs.
`Library::crop_focus_for_photos` picks the face: the largest identified face,
then the largest unnamed face, then the largest ignored face.
`refresh_face_scanned` fills `Grid::crop_focus`. The key `grid.crop` ("1" or "0") turns the crop on or off.
The key `grid.hover_fade` turns the mouseover fade on or off.
The cell margin is the key
`grid.cell_margin` (CSS on `gridview.thumbs > child`).

A photo in the grid is a `PhotoObject`. `PhotoObject` is a GObject wrapper of a
`model::Photo`. `PhotoObject::from_photo` builds one. The grid fills the
`texture` property from the thumbnail cache.

### Smooth scrolling

- `src/ui/smoothscroll.rs` gives momentum scrolling for the mouse wheel.
  `attach(scroller)` adds a capture-phase `EventControllerScroll`. Touchpad
  events go to GTK with no change.
- Each wheel step adds speed. A tick callback moves `vadjustment`. The speed
  decreases as `exp(-t / glide)`. One step moves the GTK step distance
  (`page_size^(2/3)`) times `step`.
- The grid, Faces, Characters, and New Files scrollers use it.
- The config is a thread-local `ScrollCfg` (`cfg`, `set_cfg`, `load`). The
  keys are `scroll.smooth`, `scroll.step`, and `scroll.glide`. The controls
  are in the Thumbnails settings pane.

### Tagging

- The tag tables are `tags`, `photo_tags` (`source` 0 = AI, 1 = user,
  `confirmed`), and the FTS5 table `photo_tags_fts`. `src/db/tags.rs` keeps
  the FTS row current. Use its functions. Do not write the tables directly.
- `Library::tag_state_for_photos` gives `TagState::AiOnly` or
  `TagState::User` per photo. `Grid::refresh_tag_state` fills
  `Grid::tag_state`. `refresh_face_scanned` calls it.
- The cell tag icon is a `Button` (CSS `tag-btn`) after the face-box
  `DrawingArea` in the cell `Overlay`. `build_tag_icon` draws it.
  `style_tag_btn` sets `tag-none`, `tag-ai`, or `tag-user`. The CSS in
  `app.rs` hides `tag-none` until `.thumb-cell:hover`.
- `src/ui/tagpopover.rs` is the cell popover. `Grid::open_tag_popover`
  picks the targets (the selection, or the clicked photo).
- `src/ui/tagentry.rs` is the shared autocomplete entry. The popover, the
  properties "Tags" tab, and the "Has tag" virtual-album rule use it.
- The CSS class `tag-ai` (muted blue) marks unconfirmed AI tags.
- Search: `tag:<name>` is an exact match in `Grid::filtered_photos`.
- The "Tagging" settings pane (`src/ui/settings_tagging.rs`) is a
  `Notebook` with "General" and "AI" (`settings_ai::ai_pane`) tabs. The keys
  `tag.icon_mode` (auto, hover, always, off) and `tag.icon_shape` (tag, dot,
  hash) go to `Grid::set_tag_icon`. It sets a `tagicon-<mode>` CSS class on
  the grid view and the static `TAG_ICON_SHAPE` and `TAG_ICON_OFF`.

### Face and character grouping

Both systems take a `ClusterParams` struct. The config builds it with
`FaceConfig::cluster_params` or `StyleFaceConfig::cluster_params`.

- `src/face/cluster.rs` uses greedy nearest-centroid grouping. A face joins a
  group only when it passes the centroid threshold and the member check
  (`agreement` of up to 10 sample faces). A final pass moves far-off members
  out of unnamed groups.
- `src/styleface/cluster.rs` uses HDBSCAN. `min_samples` 1 acts as single
  linkage and chains groups. Keep the default at 3 or more. The crate panics
  when `min_samples` is larger than the point count, so the code clamps it.
  `drop_outliers` moves faces farther than `max_dist` from the group centroid
  to noise.
- The setting keys are `face.cluster_threshold`, `face.cluster_agreement`,
  `styleface.cluster_epsilon`, `styleface.cluster_max_dist`,
  `styleface.min_samples`, and `styleface.min_cluster_size` (2..50, default
  2). A group smaller than the minimum size becomes noise.
- `prefs::apply_grouping_defaults_v2` writes the defaults one time and sets
  `grouping.defaults_v2`. `build_ui` calls it before the configs load. It then
  starts a regroup after the window shows. To force a new reset after a later
  default change, add a new marker key and a new function.
- Stylised scans and "Regroup now" do not run a full HDBSCAN pass. New
  faces join the nearest centroid (`src/styleface/incremental.rs`). "Regroup
  now" also runs HDBSCAN on the newest 5,000 noise faces. "Full regroup…"
  (`stylefacescan::full_regroup`) runs HDBSCAN over every face. It can take
  hours.
- The Grouping sections are `grouping_section` in `settings_faces.rs` and
  `settings_characters.rs`. "Regroup now" calls `recluster_now`.

### Unidentified section

- The Faces and Characters views have two FlowBoxes. `flow` holds the
  sub-groups and the named tiles. `uflow` holds the unnamed groups.
- `SectionHeader` in `src/ui/groupsort.rs` is a collapsible header: a line,
  an arrow, a title with a count, and an optional trailing widget. It shows
  or hides its FlowBox. The "Identified" header above `flow` is a
  `SectionHeader`. It shows only at the top level.
- `UnnamedHeader` wraps a `SectionHeader` with the sort menu. It hides when
  there are no unnamed groups.
- The collapsed keys are `facesview.identified_collapsed`,
  `facesview.unnamed_collapsed`, `charactersview.identified_collapsed`, and
  `charactersview.unnamed_collapsed` ("1" or "0").
- `sort_groups` sorts the unnamed groups. The noise group (-1) stays last.
  `order_by_similarity` chains each group to its nearest unused group.
- `Library::unnamed_group_info` in `src/db/faces.rs` gives the newest face
  time and the mean embedding per group. `style` selects the style tables.
- The sort keys are `facesview.unnamed_sort` and
  `charactersview.unnamed_sort`.
- `CharactersView::refresh` keeps tiles in place. It sorts only on `reload`.
  The `tiles` vector holds the top tiles first, then the cluster tiles.

### Face scan badges

- A photo is face-scanned when `face_scan.state = 2` or
  `style_face_scan.state = 2`. `Library::face_scanned_ids` and
  `Library::folder_face_scan_counts` are in `src/db/faces.rs`.
- The grid holds `face_scanned`. `set_photos` and `set_photos_preserving` fill
  it. The face-box `DrawingArea` draws the badge with `draw_face_badge`. The
  scan modules call `Grid::refresh_face_scanned` on `Refresh` and `Done`.
- The sidebar row is `[icon, label, badge, ubadge]`. `TreeData.face_scan` holds the
  folder counts. `album_face_scan_totals` sums them over the sub-albums.
  `face_scan_done` sets the badge visibility in `bind_row`.
- `ubadge` is a light-blue face (CSS `face-unassigned-badge`). It shows when
  the folder has a face or stylised face with no owner and `ignored = 0`.
  Triggers keep the table `folder_unassigned_faces` current
  (`migrate_unassigned_faces` in `src/db/library.rs`). A full query takes
  about 0.3 s, so do not replace the table with a live query.
  `Library::folders_with_unassigned_faces` reads it into
  `TreeData.unassigned_faces`. `album_has_unassigned` rolls it up.
  `Library::rebuild_unassigned_faces` fills the table again from a full
  count. The Settings button "Recount Unassigned Faces" calls it.
- A photo delete runs a `BEFORE DELETE` trigger. It deletes the faces first,
  so the face triggers can find the folder.
- A code path that changes face ownership must call
  `sidebar.reload_deferred()`.

### Quick assignment in normal albums

- `Grid::has_face_toggle` shows the face-box toggle for face sources and
  normal albums (`Folder`, `RawDir`, `VirtualAlbum`, `None`).
- In a normal album, the toggle calls `load_mixed_face_boxes`. It loads real
  and stylised faces. A stylised box draws dashed. The toggle stays on when
  you change albums.
- The grid menu has "Assign to Character (one-face photos)…" and "Assign to
  Person (one-face photos)…". `quick_assign` in `src/ui/vmenu.rs` puts the
  face of each photo with exactly one face into one batch. It skips other
  photos. After the assignment, it selects the photos with more than one face.
- "Assign character faces one by one…" also works in a normal album.
- `people::assign_photos_to_person_dialog` is the person batch dialog.
- `vmenu::quick_assign_photos` is the shared core. It takes a photo-id list.
  The sidebar album menu uses it too ("Assign to Character/Person (one-face
  photos)…"). The menu covers the album selection and all sub-albums
  (`Sidebar::quick_assign_albums`).

### People and Characters parity

- `FacesView` (`src/ui/facesview.rs`) is a port of `CharactersView`. Keep the
  two files in step. A change to one view needs the same change in the other.
- One click selects a tile. Two clicks open the group. A right-click opens
  the tile menu: rename, clear name, delete, name, and ignore.
- `people::name_cluster_dialog` takes a list of cluster ids.
- `people::assign_faces_per_face_dialog` is the person form of
  `characters::assign_style_faces_per_face_dialog`.
- The grid actions `assign-to-person`, `ban-from-person`, and
  `assign-person-faces-individually` mirror the character actions.

### Recent characters and persons

- `Library::note_recent` keeps up to 3 ids, newest first, in the settings
  keys `recent.characters` and `recent.persons` (`db::RECENT_*_KEY`).
- `set_style_face_character`, `set_face_person`, `merge_characters`, and
  `merge_persons` call it. So every assignment path records the use.
- The grid menu shows a "Recent" section in a character, person, or unnamed
  group view (`append_recent_items` in `vmenu.rs`). The actions
  `assign-recent-character` and `assign-recent-person` move only the faces
  of the current group (`group_face_ids`). They open no dialog.
- The character dialogs pre-select the first recent character.

### Ignored faces

- `faces.ignored` and `style_faces.ignored` mark an ignored face. `migrate`
  adds the columns. An ignored face has no owner (person or character) and no
  cluster, so every group query leaves it out. The box, count, and clustering
  queries filter `ignored = 0`.
- The shared helpers are at the end of `src/db/faces.rs` (`ignore_group`,
  `unignore_in`, `photos_with_ignored`, `ignored_boxes`, `box_matches`).
- `scan_one_photo` in `facescan.rs` and `stylefacescan.rs` reads the ignored
  boxes before it clears a photo. It ignores a new face that matches a box.
- The grid source `Source::Ignored(style)` shows the photos. The sidebar
  section `IGNORED_HEADER_ID` shows only when `sidebar.show_ignored` is "1".
- The "Do not scan" action is removed. `migrate` clears every
  `photos.skip_face_scan` flag and the scan state of those photos. The column
  stays for old databases. No query reads it.

### Library reconcile

- `reconcile::reconcile_all` walks every root on a low-priority thread
  (`freshness.rs`, nice 10, idle I/O class).
- The table `scan_dirs(path, mtime_ns)` holds each walked folder. The walk
  does not read a folder with the same mtime. It gets the subfolders of that
  folder from `scan_dirs`. An mtime less than 2 s old is stored as -1.
- The snapshot reads the photo index only for the read folders and the
  vanished folders (`Library::photo_index_for_folders`).
- `add_library_folder` and `remove_library_folder` clear `scan_dirs`.
- Tools > "Full Library Check" (`freshness::full_check`) ignores the mtimes.
- The timer starts a reconcile 15 min after the last one ended.
- A folder row with photo rows stays, also when all photos are missing.
- A full check and a returning file compare the size and the mtime. The
  trigger `photos_content_changed` then clears the hashes and the scan state.
- A move needs the same content hash. It works in one folder only.

### Background HTTP pattern

The AI backend is the template for background HTTP work. `src/ai/client.rs`
wraps a blocking `reqwest` client with a `base_url`. It sends requests and
deserializes JSON responses into `serde` structs.

`src/ui/facescan.rs` shows how to run the work off the UI thread:
1. Define a `Msg` enum for progress and results, and an event enum.
2. Create an `async_channel`. A `cx.spawn` task reads it on the UI thread
   and emits the events.
3. Spawn a `std::thread` worker. It does the blocking work and sends `Msg`
   values through a cloned sender.
4. Cancel the work with an `Arc<AtomicBool>`. Run one job at a time.
5. `src/ui/root.rs` subscribes to the events.

## Stash metadata

Combine negative StashDB and FansDB match rules only within the same AND group.
Create both video indexes after the migration adds `media_type` and `missing`.
Index video IDs for library queries. Index filenames and sizes only for present videos.
Check the SQLite query plan for Stash imports after each video index change.

Use `stashbox::Provider` for the service endpoint, API key setting, preview host and scene link. StashDB uses 0. FansDB uses 1.
Share the fingerprint and request limiter. Keep lookup history and review candidates separate by provider.
Keep one active row per video in `stash_matches`. Stage cross-service matches in `stash_candidates`, including local imports.
Use `Library::review_pending` after the replacement warning. Check the active provider and scene ID again in the transaction.

Use `src/stashapp_db.rs` for read-only access to Stash. Keep local matches in `src/db/stashdb.rs`.
Different files can share a scene ID. Check the filename, size and duration before you skip a file.
Only a unique lowest distance of 8 or less can resolve multiple local candidates.
Keep the order and count of API responses in `src/stashbox/client.rs`. Review online matches in the Tools menu.
Use the separate test profile in README.md for desktop checks. Keep API keys and private filenames outside issue reports.
Use `StashJobs::generate_fingerprints` for local generation. Check cancellation before each FFmpeg operation.
Pass explicit `FingerprintScope` values from the sidebar. An empty selection must never start a library scan.
Use `Library::stash_queue` for both local generation and online identification. Keep the selection through the API key dialog.
Only the Tools commands use `FingerprintScope::Library`. Keep saved fingerprints when the user cancels a job.
Queue unmatched videos before matched videos across all selected scopes. Import file fingerprints independently of scene IDs.
The metadata command calls `read_file_fingerprints` and `Library::import_stash_fingerprints` before the scene import. Preserve existing hashes and skip ambiguous files.
Keep `video_metadata.stash_phash` independent of `stash_matches`. Zero means no cached fingerprint. Negative values are valid.
Use `Library::stash_badges` for both grid badges. Refresh the grid and Pic Info when the job stops.
Keep the latest online result and UTC time in `stash_lookups`. Only online matches supply dates during migration.
Normal identification skips misses and rejections for 30 days. API errors permit immediate retries. Manual retries exclude existing matches.
Do not record a local fingerprint or a cancelled request as a failed lookup. Discard results for changed videos.
`src/ui/root/stash_review.rs` displays one pending match. Keep the decision buttons in the dialog footer.
Use the poster worker for the local video. Request the remote cover only when the user selects **Load preview**.
Keep the API key on the GraphQL request. Check the scene ID before each decision.
Use `stashbox::durations_match` even for distance zero. Keep each PHASH with its file duration. Check the scene duration when available.
Keep distinct scenes at the lowest valid distance. Store ties in `stash_candidates` until the user accepts one scene or rejects all choices.
Keep the original lookup time when the user makes a decision. Check older pending matches with **Check candidates** before acceptance.

## PTR tag database

Read `PTR_PLAN.md` for the protocol and the
handoff.

- `ptr-sync` (`src/bin/ptr-sync.rs`) does the first sync. CI ships it as
  `ptr-sync-linux-amd64`. The app does only the refresh.
- `mappings` has the key `(hash_id, tag_id)` and no second index. An A/B
  test gave a 38% smaller file and a 2.5x faster apply.
- `src/ui/ptrui.rs` holds the settings tab, the refresh and move jobs, and
  `lookup` and `import`. The setting keys are `ptr.*` in `src/ui/prefs.rs`.
- `ptrui::lookup` returns `None` when the PTR is off, a move runs, or the
  file has no lookup index. All PTR UI hides then.
- The popover (`tagpopover.rs`, `fill_ptr`) and the grid menu
  ("Add PTR tags") add PTR tags as user tags (`TagSource::User`).
- Never run a full sync on the development machine. Test with
  `--stop-at 300` into `/var/tmp`.

## CI

`.gitea/workflows/build.yaml` runs on the `debian-go` runner after a push to `main`. Rule three describes the Markdown exception.
CI tests the root package, the playback crate and local video formats. It does not launch the GUI.
The rolling release includes `pichouse-linux-amd64` and `ptr-sync-linux-amd64`.
Verify the run by its source commit. The CI version commit alone does not confirm that the build passed.

`.gitea/workflows/release.yaml` is manual only (`workflow_dispatch`, run from
the Gitea Actions UI with a version input) — see RULE THREE, Named release.

## Conventions

- All major changes are committed and pushed (push triggers CI).
- Keep AGENTS.md and README.md updated as the build progresses.
- Do regular handoffs to HANDOFF.md when the working context gets large.
