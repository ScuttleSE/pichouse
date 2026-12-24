# pichouse

A Picasa-like photo library application for Linux, written in Rust.

pichouse lets you add one or more library folders through a Settings dialog,
scans them into a local SQLite database, generates cached thumbnails, and lets
you browse your photos through a Picasa-style interface: a collapsible sidebar
on the left (with a year-grouped Library tab and a raw filesystem Folders tab),
a thumbnail grid in the center, and a properties panel on the right.

## Features (milestone 1)

- Add or remove library folders via a Settings dialog (extensible for more
  settings later).
- Folders scanned into a local SQLite database (`library.db`); scans can be
  stopped from the status bar.
- **Fast two-phase import.** For large imports the folder tree and grid appear
  almost immediately: Phase 1 records only the file/folder structure, and a
  background Phase 2 fills in EXIF date, dimensions, the content hash, and the
  thumbnail per photo. Un-enriched photos show a filename placeholder until
  their thumbnail lands. Opening a folder moves its photos to the front of the
  enrichment queue, and an interrupted import resumes on the next launch.
  *Postpone thumbnail scan until a folder is opened*, in Settings → Library
  Folders, stops after Phase 1 for every new import: the folder tree fills in,
  but photo details and thumbnails are read only for a folder you open. A
  *Scan Thumbnails Now* button in the same pane runs the postponed work for
  one library folder on demand.
  The pending count includes only present photos that still need enrichment in the selected folder and its subfolders.
  The first start after an update can take longer while SQLite creates new indexes.
- **Library freshness.** pichouse keeps the library in step with disk. It
  reconciles disk against the database on startup, on demand (**Tools → Refresh library**),
  and on a periodic timer: files added on disk appear,
  and files removed are marked "missing" (shown dimmed) so their tags survive a
  temporary unmount or move. A file that reappears — including under a new name
  (a move) — reuses its existing row. On local folders an inotify watcher reacts
  quickly; on network drives (NFS/SMB), where inotify cannot see remote changes,
  the periodic reconcile keeps things fresh.
- **New Files view.** A "New Files" entry at the top of the Library tab collects
  files added to your library folders *after* the initial scan. Selecting it
  shows them grouped by folder (a header per folder, thumbnails below). Entries
  drop off automatically after two weeks. Removed files are marked "missing" and
  shown dimmed so their tags survive a temporary unmount or move.
- Browsing reflects the cached database state by default.
- Thumbnails generated on first view and cached separately (`thumbs.db`).
- Drag the right edge of the left sidebar to change its width. Each profile keeps its own width.
- Use **Ctrl-click** to add or remove a folder or album. Use **Shift-click** to select a range of visible rows.
  Use **Ctrl+Shift-click** to add a range. A single click replaces the selection. The arrows expand or collapse branches.
  Drag a selected row to move the selection. A selected parent keeps its children. Right-click a selected row for shared actions.
  You can select folders from **New folders** with regular albums. Select virtual albums separately.
  **Delete Albums** removes albums and their sub-albums. It keeps all files and folders on disk.
- Right-click a folder. Select **Create Album from Folder** to put it in a new album with the same name and parent.
  For several folders, select **Create One Album per Folder** or **Create One Album for All Folders…**.
  For one shared album, enter a name. The dialog shows the nearest common parent.
  Folders in **New folders** have no parent album. Their new albums appear at the top level.
  These actions change only album membership. They leave files and directories on disk unchanged.
- **New folders** shows the parent location in the album tree, for example `Travel → Europe → Spain`.
  If no single album path applies, the header shows the location relative to the library root.
  The library hides unassigned folders with no present photos or videos after a library check. It retains missing file records and tags.
- Left sidebar tabs:
  - **Library** — a virtual organisation of scanned folders. Folders not yet
    filed appear under "New folders". Right-click to create Albums and
    Sub-Albums, then move folders into them (multi-select and drag-and-drop
    supported). Album membership is virtual and never moves files on disk.
    Right-click an album and select "Squash Album" to hide its sub-albums and
    folders. Click the squashed album to see the photos of all its sub-albums
    in one grid. "Unsquash Album" shows the tree again. No data changes.
  - **Folders** — a live filesystem tree that drills into each added root's
    subfolders. Thumbnails already generated during scanning are reused, so
    reopening a folder is fast.
- Thumbnail grid with a size slider that snaps to preset sizes.
- Properties panel for the selected photo.
- **Non-destructive editing.** An "Edit" tab in the right-hand panel (next to Pic
  Info and Tags) applies flip, straighten, crop, brightness/contrast, and
  per-channel color levels. Edits are stored in `library.db` and applied at view
  time and to thumbnails; the original file on disk is never changed. Open it
  from the viewer's Edit button or right-click → Edit on a thumbnail. Toggle
  "View original", "Revert all", or "Export copy…" to bake the edits into a new
  file. Immich photos can be edited too (the full asset is fetched on demand).
- **Baked export.** Right-click one or more thumbnails → "Export edited copy…" to
  write new files with edits applied. A dialog picks JPEG/PNG and JPEG quality,
  remembered for next time; several photos export into a chosen folder.
- **Color levels for negative scans.** Per-channel (R/G/B) black/white/gamma with
  a live, draggable histogram per channel and a one-click Auto levels (from the
  histogram) to fix color casts. Save named levels presets and apply a preset to
  a whole folder at once.
- **Path tooltip.** Hover a thumbnail to see its filename. Hold Shift to add the
  parent folder. The tooltip adds one more folder after each interval, up to the
  library root folder. Set the interval in Settings → Appearance.
- **Alt preview in Faces and Characters.** Hover a tile and hold Alt. The tile
  shows a random photo of that person or character. A new photo shows every
  second. Release Alt or move the pointer away to see the face again.

## Tagging

- Each grid cell has a tag icon in the top-right corner.
  - A grey outline icon shows on mouseover when the photo has no tags.
  - A white icon shows when the photo has your tags (or confirmed AI tags).
  - A muted blue icon shows when the photo has only unconfirmed AI tags.
- Click the icon to see the tags and to add more. When the photo is part of
  a selection, the popover works on all selected photos. Each tag shows a
  count, for example `cat (3/5)`.
- The tag entry autocompletes from your existing tags. Use Up, Down, and Tab
  or Enter to pick a suggestion.
- Unconfirmed AI tags show in muted blue. Click the check mark to confirm one.
- Search: type `tag:cat` for the exact tag `cat`. Plain text matches
  filenames and tags.
- Virtual albums: the "Has tag" rule has the same autocomplete.
- *Settings → Tagging → General* sets when the tag icon shows (tagged
  always and untagged on mouseover, only on mouseover, always, or off) and
  its shape (tag, dot, or hash sign). The AI settings are on the *AI* tab.

## AI-based tagging (local, optional)

pichouse can generate keyword tags for your photos using a **local** vision
model. Nothing leaves your machine and no models are downloaded automatically.

- **Backend:** a local [Ollama](https://ollama.com) HTTP server
  (`127.0.0.1:11434`). Install Ollama and pull a vision model, e.g.
  `ollama pull moondream` (small/fast) or `ollama pull llava`.
- **Runs on CPU or GPU** — whichever Ollama is configured to use.
- **Enable it** in *Settings → Tagging → AI*: toggle it on, choose the model, and
  optionally let pichouse start Ollama automatically. Use *Test Connection* to
  verify the server and model are available.
- **Run tagging** from **Tools → AI tagging**. Select the current folder, the entire library or a selected photo.
  The status bar shows progress. You can stop the job. You can
  also tag a single selected photo from the *Tags* tab of the properties panel.
- **Tag management:** the *Tags* tab lets you add user tags, confirm or remove
  AI tags per photo. **Tools → Tag Manager** renames, merges, and
  deletes tags across the whole library.
- **Sort by:** Select a filename, folder, date taken, date added, date modified, file size, resolution or unassigned faces.
  The arrow reverses the order. For unassigned faces, select **First** or **Last**.
  Each folder, person, character, virtual album and squashed album keeps its own order.
  Select **Sort by → Use global default** to remove the individual preference.
  Set the default in **Settings → Thumbnails → Global sort order**. **Original order** restores the order for each view.
  Open an unidentified group to sort its photos. All unidentified character groups share one photo order.
  Unidentified people share a separate photo order. The group menu controls the order of the groups.
- **Viewing:** Use **Tools → Show faces** for face boxes. Use **Tools → Slideshow** to start a slideshow.
- **Search:** the toolbar search box matches filenames **and** tags (via a
  full-text index), so typing `beach` finds every photo tagged `beach`.

All tags are stored in `library.db`. AI and user tags share one table and are
distinguished by a source flag.

## PTR tag database (optional)

pichouse can use a local copy of the Hydrus Public Tag Repository (PTR). It
shows PTR tags for photos that are byte-identical to a file in the PTR. A
re-saved or resized copy does not match. This is most useful for booru,
anime, and furry art.

The database is large (about 75 GB, measured in October 2026). Put it on an SSD.
Do not put it on a network drive or a FAT32 drive.

1. Get the public access key at
   <https://hydrusnetwork.github.io/hydrus/access_keys.html>.
2. Download `ptr-sync-linux-amd64` from the release page.
3. Run the first sync. It can take many hours. You can stop it and start it
   again. It continues from the last applied update.

       PICHOUSE_PTR_KEY=<key> ./ptr-sync-linux-amd64 /path/to/ptr.db

   Add `--max-gb-per-day <GB>` to limit the download rate.
4. In pichouse, open Settings → Tagging → Tag Database (PTR). Turn on the
   database. Set the location to the folder of `ptr.db`. Enter the key.

The tab also sets the server, the download limit, the hidden namespaces, and
the parent tags option. "Refresh now" downloads the new updates. When you
change the location, pichouse can move the existing database for you.

PTR tags show in the tag popover of a thumbnail, in an italic brown color.
Click "+" to add one tag, or "Add all". The grid right-click menu has "Add PTR
tags" for the selected photos. Added PTR tags become user tags.

## Duplicate image finder

Open the toolbar **Tools** menu and pick **Find Duplicates…**. Choose a scope
(current folder, selected albums, or the whole library) and a similarity level.

- Byte-identical files match by their stored SHA-256 hash.
- Visually similar files (resized, re-compressed, minor edits) match by a
  64-bit perceptual hash (dHash). The slider sets the maximum Hamming distance.
- Each group auto-selects the "worse" copy for deletion and keeps the best one
  (larger pixel area, then more lossless format, then larger file, then older).
- Results show one group per row, each inside a framed box. The marked
  "worse" copy shows a red **X**. Click any photo to move the X to it. Click the
  X to unmark. The **Delete marked** button then removes the marked files.

## Immich integration (optional)

pichouse can connect to an [Immich](https://immich.app) server and browse its
albums and photos alongside your local library.

- **Connect** in *Settings → Immich*: enter your server URL and API key, then
  *Test Connection*.
- Immich albums appear in the sidebar next to your local Albums, and their
  photos load into the same thumbnail grid, viewer, and properties panel used
  for local photos.
- **Editing works too.** Immich photos support the same non-destructive
  editing as local photos (flip, straighten, crop, brightness/contrast, color
  levels) — the full-resolution asset is fetched on demand, and edits are
  applied at view time without modifying anything on the Immich server.
- Thumbnails for Immich photos are cached locally, per connected server
  (`immich-thumbs-<server-id>.db`), alongside the rest of pichouse's data.

## Facial recognition (local, optional)

pichouse can detect faces, group the same person across your library, and let
you name people — Picasa "People"-style. It is **off by default** and all
processing stays on your machine.

- **Backend:** in-process [ONNX Runtime](https://onnxruntime.ai) through the
  `ort` crate. The models are **YuNet** (face detection, MIT) and **SFace**
  (face embedding, Apache 2.0) from the OpenCV Zoo. They run comfortably on a
  CPU that is a few years old.
- **First use downloads everything.** The ONNX Runtime library and the two
  models download into the data folder (`~/.local/share/pichouse/`) the first
  time you enable faces, each with a verified SHA-256. Nothing is shipped in the
  binary and nothing is downloaded until you ask.
- **Enable it** in *Settings → Faces*: toggle it on, click *Download models*,
  then *Scan for faces now*. Turn on *Scan new photos automatically* if you want
  new imports scanned without asking.
- **Name people** with *Review people*: it shows unnamed groups as face crops.
  Name a group to create a person, or merge a group into an existing person.
- **Unidentified groups** show below a horizontal line in the People and
  Characters views. A menu sorts only these groups: most images, fewest images,
  newest group, oldest group, or similar together. "Newest group" uses the
  time of the newest face in the group. "Similar together" puts groups with
  similar faces next to each other. The sort does not join or change a group.
- **Browse a person** from the **People** section in the Library sidebar:
  selecting a person shows every photo they appear in.
- **Smart albums** can use a *Contains person* rule, so a virtual album can hold
  every photo of a chosen person.
- **Privacy:** *Delete all face data* removes every face, person, and grouping.
  Photos on disk are never changed by face detection.

Faces, people, and per-photo scan state live in `library.db`; face-crop
thumbnails live in `face-thumbs.db`.

### People vs. Characters: two separate recognition pipelines

**People** (above) detects and groups *human* faces using YuNet/SFace.
**Characters** is a separate pipeline for *stylised* art — anime, cartoons,
illustrations, furries — using its own detector (an anime-tuned YOLOv8-nano)
and a CCIP CaFormer embedder trained for anime character re-identification
(both from [deepghs](https://huggingface.co/deepghs); the embedder is
OpenRAIL-M licensed, the detector MIT). Both pipelines live under *Settings →
Faces* and work the same way day-to-day (scan, review, name, browse), but
they run independently: a photo can be grouped by one pipeline, both, or
neither, depending on whether it contains real or drawn faces.

### Face scan badges

A small green face shows when the face scan is done:

- **Photo:** at the bottom-right corner of the thumbnail. The human face scan
  or the stylised face scan must be done for the photo.
- **Folder and album:** after the name in the sidebar. Every photo in the
  folder or album must have the badge. For an album, this includes all the
  photos in its sub-albums. A photo whose scan failed blocks the album badge.
  Missing files do not count.

The sidebar does not show the album badges while a library scan runs.

### Grouping settings

Each of *Settings → Faces* and *Settings → Characters* has a **Grouping**
section. A value saves when you change it. The new values apply on the next
scan, or when you click *Regroup now*. A regroup keeps the faces of named
people and named characters.

- **Faces**
  - *Match strictness* (0.30–0.70, default 0.45). A higher value makes more,
    smaller groups.
  - *Group member agreement* (0–100 %, default 50). A new face must also match
    this part of a group's sample faces. Zero turns the check off.
- **Characters**
  - *Match strictness* (0.05–0.30, default 0.15). This is the largest cosine
    distance from a face to its group centre. A lower value makes more, smaller
    groups and more unclear faces.
  - *Group merging (epsilon)* (0.00–0.50, default 0.00). A higher value merges
    near groups.
  - *Minimum samples* (1–10, default 3). A higher value stops chains of similar
    faces from linking two characters into one group.

Older builds used looser defaults. On the first
start after the update, pichouse writes the new defaults one time and regroups
all faces.

### Managing face and character groups

The People view and the Characters view show one tile per group. Both views add
faces during a scan. The Characters grid keeps a stable order. A new group
appends at the end. A tile does not move after it appears.

You manage a group in two places:

- **Group tile (double-click, single-click, right-click).** A double-click opens
  the group's photos. A single click selects the group. Select more groups with
  more single clicks. A shift-click selects every group between the last clicked
  group and the shift-clicked group. A selection bar then shows *Ignore
  selected* and *Clear selection*. *Ignore selected* ignores every face of the
  selected groups. A right-click on a tile opens a menu. A named tile offers
  *Rename*, *Clear name*, *Delete character*, and *Ignore this group*.
  *Clear name* makes the group unnamed again and keeps its members. An unnamed
  tile offers *Name this group* and *Ignore this group*. When more than one
  unnamed group is selected, *Name this group* names every selected group as one
  new character.
- **Photo grid (right-click).** Open a group, then right-click one or more
  photos. In a character group you can *Remove from this character* or
  *Not this character (ban)*. A ban records a rejection, so a re-scan never adds
  the photo to that character again. In an unnamed group you can
  *Remove from this group*. In every person, character, or unnamed group you
  can *Ignore these faces*.

### Ignored faces

*Ignore these faces* ignores the faces of the open group in the selected
photos. Other faces in the same photos do not change. An ignored face shows in
no group, has no face box, and is not grouped again. The photo stays
face-scanned, so it keeps its green badge. A re-scan of the photo ignores a new
face again when it overlaps an ignored face by at least half.

To see or undo ignored faces, turn on *Show ignored faces in the sidebar* in
*Settings → Faces* or *Settings → Characters*. It is off by default. The
sidebar then shows an **Ignored** section with *Ignored Faces* and *Ignored
Characters*. Open one, select photos, right-click, and choose *Un-ignore these
faces*. pichouse then regroups the faces.

The old *Do not scan* action is gone. On the first start after the update,
pichouse clears the old marks. The next face scan finds the faces of those
photos again.


### Controlling CPU/GPU load

Even when Ollama runs the model on the GPU, vision models do image
preprocessing (the CLIP/`mmproj` embedding step) and prompt prefill that may run
on the CPU, which can spike CPU usage during a batch.

**Can the vision preprocessing run on the GPU?** Sometimes — it is decided by
Ollama, not pichouse. It runs on GPU only when Ollama's llama.cpp build supports
GPU for the vision encoder *and* there is enough free VRAM to offload it. If the
language model already fills VRAM, Ollama pushes the overflow (encoder/prefill)
to the CPU. Check with `ollama ps` while tagging: "100% GPU" means only prefill
is on CPU; a split like "52%/48% CPU/GPU" means the model does not fully fit —
use a smaller model or quantization (e.g. `moondream` instead of `llava:13b`).

pichouse exposes knobs (Settings → AI Tagging) that reduce CPU load:

- **Concurrency** defaults to **1**. Parallel requests to a single local GPU do
  not improve throughput and make Ollama spin up extra runners or do parallel
  CPU prefill.
- **CPU threads** caps how many CPU threads Ollama may use (`0` = automatic).
- **Context size** caps the context window (`0` = model default); smaller
  reduces CPU-side prompt prefill.
- **Max tokens** caps generated tokens per image (default `128`). Some models
  (notably `llava`) can generate without stopping and never return; this cap
  guarantees tagging finishes.
- The model is kept resident between images (`keep_alive`) so it is not reloaded
  mid-batch.

Per-image timing (`load`, `prompt_eval`, `eval`) is written to the log so you
can see where time is spent.


## Tech stack

- **Language:** Rust (2021 edition, binary crate `pichouse`)
- **GUI:** [GPUI](https://www.gpui.rs/) through `gpui-kit` (GPUI 0.3 and
  gpui-component). Native desktop, GPU rendered.
- **Database:** `rusqlite` with the bundled SQLite (includes FTS5)
- **Images:** `image` + `fast_image_resize` (Catmull-Rom resize)
- **EXIF:** `kamadak-exif`
- **AI tagging:** `reqwest` (blocking, rustls-tls) + `serde`

Databases are stored in `~/.local/share/pichouse/`.

## Profiles

Use `--profile NAME` to start a separate profile. A profile has its own
settings and its own databases.

    pichouse --profile private
    pichouse --profile work

- A name can contain letters, digits, `-`, and `_`.
- The data of a named profile is in `~/.local/share/pichouse/profiles/NAME/`.
- The config file of a named profile is in
  `~/.config/pichouse/profiles/NAME/config`.
- All profiles share the ONNX runtime, the face models, and the default
  `ptr.db` path.
- With no `--profile`, pichouse uses the default profile in
  `~/.local/share/pichouse/`.
- Two different profiles can run at the same time. The window title shows the
  profile name.

## AI tagging prerequisites (optional)

AI tagging needs a local [Ollama](https://ollama.com) install with a vision
model pulled (e.g. `ollama pull moondream`). pichouse adds no build-time
dependencies for this — it talks to Ollama over local HTTP. The feature is off
by default and the app runs normally without Ollama present.

## System prerequisites (Debian 13)

    sudo apt-get update && sudo apt-get install -y gcc pkg-config libxkbcommon-x11-dev libxkbcommon-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev nasm libasound2-dev

The build needs Rust 1.100 or later. At run time, the binary needs a Vulkan
driver and a Wayland or X11 session.

## Build and run

    cargo build
    cargo run

## Problem Files

Select **Tools → Check Media Files → Quick check** to find problems in the current profile.
Pichouse decodes each local image. It checks video metadata and thumbnails and tries the viewer decoder.
For seekable videos with a known duration of at least one second, it samples the start, middle and 90% position.
Use **Full check** to also decode all video and audio streams with `ffmpeg`. This can take hours on a NAS.
Both checks require `ffprobe` for videos. The checks do not change your media files.

The status bar shows progress. Select **Cancel media check** to stop. An active file read or decoder operation can delay cancellation.
Pichouse keeps completed results. It skips unchanged files that passed the requested check. It retries failures.
**Tools → Full library check** compares the library with the disk. **Tools → Check Media Files** checks media decoding.

**Problem Files** appears in the sidebar when Pichouse records a problem. Select it to see all affected files.
Expand the arrow to filter by video playback, image decoding, metadata, thumbnail or read errors.
The total counts each file once. A file can appear in several categories. **Missing Files** remains separate.
Use **Photos** or **Videos** to narrow the results. Select one file to see its errors in **Pic Info**.
Select **Copy errors** to copy all messages for that file. Each **Pic Info** field also has a copy button.
To copy part of a value or tag, select the text and press **Ctrl+C**. Use **Ctrl+V** in an editable field.

Pichouse also records errors during normal use. A missing decoder or a temporary read error can prevent playback of a valid file.
A successful retry clears the corresponding error. Only a full check clears a stream error from a previous full check.
If you replace a file, use **Tools → Full library check** to detect changes in size or modification time.

## Local video discovery

Pichouse indexes MP4, MKV, MOV, M4V, WebM, MTS, M2TS and TS files by default.
It also indexes AVI, WMV (ASF), MPG and MPEG program streams, and FLV files.
After the update, Pichouse checks unchanged folders once per profile if discovery is active.
To disable discovery, clear **Settings → Library Folders → Discover videos**.
Pichouse keeps the videos that it already indexed. When you enable discovery again, Pichouse checks existing folders for videos.

Playback depends on the codecs in each file. For MTS, M2TS and TS, Alhazen reads H.264 and HEVC video.
It cannot play MPEG-2 video in these containers. Pichouse checks TS packet boundaries to exclude TypeScript files.
Use MP4 containers for M4V files. The player cannot read raw video streams.

For AVI, WMV, MPG, MPEG and FLV, Pichouse loads the system FFmpeg libraries when you open a video or request a thumbnail.
The rolling build tries FFmpeg 9, 8 and 7 in that order. It selects the first complete set of compatible libraries.
Install the `ffmpeg` package for these libraries and `ffprobe`. Pichouse uses `ffprobe` separately for metadata.
Pichouse reads the original file directly. It uses VA-API when available and supports software decoding.
Alhazen controls playback and audio synchronization. A missing index can slow seeks on a NAS.
For other video formats, Pichouse tries Alhazen first. If Alhazen rejects the container at open, Pichouse tries the FFmpeg libraries once.
The viewer, thumbnails, timeline previews and frame extraction use this rule. If both readers fail, Pichouse reports both errors.
The retry does not change the file. It cannot restore missing video data.
For builds, install `libavformat-dev`, `libavcodec-dev`, `libavutil-dev`, `libswscale-dev` and `libswresample-dev`.
By default, source builds support the installed headers only. CI uses FFmpeg 7 system headers and separate headers for versions 8 and 9.

Use **All**, **Photos** or **Videos** on the toolbar to filter the grid and New Files.
The filter keeps the current album and search text. Search accepts file names and tags. Use `tag:name` for an exact tag.
The filter starts at **All** when Pichouse starts.

Albums and virtual albums can contain photos and videos. Manual tags apply to all selected files.
Virtual album rules use the file modification date if a video has no capture date.
If both dates are unknown, the video does not match a date rule.

Use **Edit Rules** on a virtual album to combine these conditions with tags and other rules:

- **Media type is**: Select **Photo** or **Video**. This rule works without video metadata.
- **Duration at least** and **Duration at most**: Enter seconds with up to three decimal places. Both limits include the specified time.
- **Video resolution is**: Enter the display width and height after rotation, for example `1920x1080`.
- **Video codec is**: Enter the codec name from `ffprobe`, for example `hevc`, `h264` or `av1`. Letter case makes no difference.

If a video lacks a value, it cannot match a rule for that value.

Rotate and Export process only the photos in a mixed selection.
**AI tag selected photo** uses the first selected photo in the view. It skips videos.
The editor, face scanners and duplicate finder also skip videos.

A play icon identifies videos. The duration shows minutes and seconds, with hours for longer videos.
An unknown duration shows `–:––`. A positive duration shorter than one second shows `0:01`.

Install `ffprobe` from the Debian `ffmpeg` package for video metadata. A background worker reads the metadata into `library.db`.
If `ffprobe` is unavailable, Pichouse still lists the files. Restart Pichouse after you install `ffprobe`.

The grid and New Files request video thumbnails on demand. One worker extracts each frame with audio disabled.
For automatic thumbnails, the worker requests a frame at 10% of the duration, up to 30 seconds. For clips shorter than one second, it uses the first frame.
It uses the display rotation from the metadata and preserves the aspect ratio. The maximum dimensions are 640 × 640 pixels.
If extraction fails, the cell shows **Video**.

Each profile has a separate `video-thumbs.db`. All grid sizes use the same JPEG for a video.
The cache checks the library ID, file size, modification time, display rotation and selected position. A cache hit requires no video file access.
The library clears the saved positions when it detects a change in size or modification time.
It cannot detect a replacement with the same size and modification time. Use **Auto thumbnail** and **Start from beginning** in this case.
Use **Settings → Thumbnails → Show Video Cache Size** to see the count and JPEG data size.
**Clear Video Thumbnail Cache** preserves the photo caches and library metadata. Visible videos can generate new thumbnails immediately.

## Stash metadata import

### StashDB and FansDB

To list videos without metadata from either service, require all three conditions in a virtual album:

- The media type is **Video**.
- The StashDB match is **No**.
- The FansDB match is **No**.

The purple **S** identifies StashDB metadata. The orange **F** identifies FansDB metadata. The teal fingerprint works with both services.
Each service uses its own API key, lookup history, retry period and review queue. The services share the request limit.
The endpoints are `https://stashdb.org/graphql` and `https://fansdb.cc/graphql`.

Select **Tools → Import Stash metadata…** to import both services from the local Stash database.
For a new video with both links, Pichouse processes StashDB first. The FansDB entry then awaits review.
For online identification, right-click a folder or album. Select **Identify via FansDB…** or **Identify via StashDB…**.
Only the selected service receives fingerprints. The Tools menu has separate commands for the full profile.

One video can have one active scene. A match from the other service waits for your decision.
Select **Tools → FansDB → Review matches…** or **Tools → StashDB → Review matches…** for the incoming service.
Check the warning. Select **Replace metadata…** and confirm to replace the current title, studio, date, performers and scene tags.
Rejection keeps the current metadata. Neither action changes your library tags or the shared fingerprint.

Pic Info shows both lookup histories. Virtual albums have separate metadata and identification status rules for each service.

### Local fingerprints

Select **Tools → Stash fingerprints → Statistics…** to check the current profile. The counts exclude missing files.
The teal fingerprint on a video thumbnail indicates a saved Stash fingerprint.
A video can have either badge or both. **Pic Info** shows the fingerprint in hexadecimal.

Select **Tools → Import Stash metadata…** before you generate fingerprints. This command imports both file fingerprints and scene metadata.
If you imported metadata with an earlier version, repeat the import once to get missing fingerprints. Files without a scene ID also qualify.
It uses the saved Stash database path or asks for a path. It checks the filename, size and duration (within 0.5 seconds).
It skips ambiguous fingerprints and keeps existing fingerprints. It does not contact StashDB.
Select **Cancel Stash import** to stop. The library keeps completed batches.

Right-click a folder, album or virtual album in the sidebar. Select **Generate Stash fingerprints**.
You can select multiple items. A folder includes its own files. An album includes its subalbums.
Virtual albums use their current membership. Each video runs once, even if several selected items contain it.
For the full profile, select **Tools → Stash fingerprints → Generate for entire library…**. Confirm the operation.

FFmpeg processes videos locally. This command makes no StashDB requests.
It processes videos without a Stash match first across the entire selection. Videos with a Stash match come last.
It skips saved fingerprints, including fingerprints from Stash. Videos without a positive duration must wait for metadata extraction.
The status bar shows progress. Select **Cancel fingerprints** to stop after the current FFmpeg operation.
The next run keeps completed results. The grid refreshes when the job ends.

The virtual album rule **Has Stash fingerprint** applies only to videos.
To find videos without metadata, require **Has StashDB metadata → No** and **Has FansDB metadata → No**.

### Online identification

Right-click a folder, album or virtual album. Select **Identify via StashDB…** to check only the sidebar selection.
Pichouse generates missing fingerprints for eligible videos. It skips existing matches and pending candidates from the selected service.
For the full profile, select **Tools → StashDB → Identify remaining videos in entire library…**.
Select **Cancel identification** in the status bar to stop hashing or online identification. An active HTTP request can finish first.

Pichouse checks the duration even when the fingerprint distance is zero. Each fingerprint must have a positive duration within two seconds of the local video.
If StashDB supplies a scene duration, it must also pass this check. Pichouse skips videos without a local duration before the request.
If several scenes tie for the lowest valid distance, Pichouse keeps all of them for review. Each video appears once in the queue.
Pichouse assigns no scene metadata for a tie until you accept a candidate. To recover earlier ties recorded as **No match**, use **Retry StashDB lookups…**.

**Pic Info** shows the latest StashDB result and lookup time in UTC. The virtual album rule **StashDB identification status** has five choices:

- **No lookup recorded** includes local imports without an online lookup. Earlier versions did not save unsuccessful attempts.
- **Matched** includes online matches that await review and accepted matches.
- **No match** means that no scene passed the distance and duration checks.
- **Rejected** means that you rejected the candidate. The date is the original lookup time.
- **API error** means that the request failed. The next identification can retry immediately.

Normal identification skips **No match** and **Rejected** for 30 days after the lookup.
Right-click a folder or album. Select **Retry StashDB lookups…** to bypass the wait for that selection.
The retry command checks only previous misses, rejections and API errors. It skips videos with existing metadata.
The Tools menu also has a retry command for the entire profile.
Pichouse clears the result when the file size or modification time changes. Local hashing alone does not record an online lookup.

### Import and verification

1. Start `pichouse --profile stash-check` for a separate test library.
2. Add a small folder with known Stash matches and a few identifiable videos without local matches.
3. Wait for video metadata extraction to finish.
4. Select **Tools → Import Stash metadata…**. Enter the path to the Stash SQLite database.
5. Check the counts in the status bar. Compare the **Scene** tab for several videos with Stash.
6. Repeat the import. The count of new matches should be zero if the library did not change.
7. Right-click the test folder. Select **Identify via StashDB…**. Enter the API key in the application.
8. Check the hashing and matching counts. Select **Tools → StashDB → Review matches…**.
9. Compare the local poster and file details with the proposed scene. Use **Previous video** and **Next video** to skip a decision.
10. Select **Load preview** to request the scene cover and check the durations. Some scenes have no cover.
11. Use **Play local video** for the system player. Use **Open scene** for the StashDB page in your browser.
12. For a tie, use **Previous candidate** and **Next candidate** to compare scenes for the same video.
13. Select **Accept** to keep the displayed scene. Select **Reject all** to remove all candidates for that video. A single candidate has a **Reject** button.

The local import reads the Stash database without network access. Different files can share a scene ID.
Older pending matches need a fresh check before acceptance. **Check candidates** sends the fingerprint to StashDB and replaces the older suggestion with the current results.
Pichouse keeps previously accepted matches. Review shows the scene duration and the fingerprint duration separately.
The online action sends perceptual hashes for eligible unmatched videos to stashdb.org.
Each request contains up to 30 fingerprints. Each Pichouse process starts at most 50 requests per minute, at least 1.2 seconds apart.
The profile stores the database path and API key. The review list includes only online matches with distances from 0 to 8.
Rejection removes the purple badge and keeps the fingerprint.

## Video viewer

Open a video from the grid or New Files. The viewer uses the default audio device.
If the device is unavailable, the viewer plays the video without sound. Video thumbnails always use silent decoding.
The controls show elapsed time and duration. Drag the timeline to select a time. Release it to seek.
Move the pointer along the timeline to see the time and a preview for that second.
The time appears first. A separate decoder reads the preview without audio. A slow network drive can delay the image.
The viewer keeps up to 32 previews in memory for the current video. It saves no previews to disk.
The controls hide after three seconds of playback without input. Move the pointer to show them again.
The viewer keeps the volume and mute settings between videos until you exit Pichouse.

After one second of playback, Pichouse can save the position in the current profile.
It saves the position every five seconds, when you pause and when you close the video.
When you open the video again, select **Resume at** or **Start from beginning**. Space and K select **Resume at**.
Pichouse clears the position when playback reaches the end.

Pause the video to select a frame. The following controls use the frame in the viewer. The timeline preview has a separate position.

- **Save frame** writes a PNG beside the video. It uses the source resolution and applies display rotation.
  Pichouse adds the frame time to the file name. If the file exists, Pichouse adds a number. The library indexes each new PNG.
- **Set thumbnail** uses the frame in the grid and New Files. Each profile keeps its selection when you clear the thumbnail cache.
- **Auto thumbnail** restores the automatic selection.

| Key | Action in a video |
| --- | --- |
| Space or K | Pause, resume or replay. |
| J or L | Move back or forward five seconds. |
| Up or Down | Increase or decrease volume by five percentage points. |
| M | Mute or restore sound. |
| F or F11 | Enter or exit full screen. |
| Left or Right | Select the previous or next file with the default shortcuts. |
| Escape | Exit full screen. Press Escape again to close the viewer. |

Full screen continues between videos. Selecting a photo restores the library layout.
The slideshow skips videos. The viewer keeps the last frame on the screen when playback ends.
Run `pichouse --playback-licenses` to read the playback notices and license.

For performance measurements, start Pichouse with `-v`. The `video-stats` lines identify the video by library ID.
`dropped` counts frames that the engine skipped. `replaced` counts pending images that a newer frame replaced before the UI received them.
`seek_ms` measures the time from the seek request until the worker prepares a frame. It excludes GPU upload and display time.
`cpu` shows the average CPU use of the Pichouse process since playback started. One fully used CPU core equals 100%.
`rss` shows current resident memory. These process measurements exclude separate processes such as FFmpeg.

## Alhazen playback test

We selected Alhazen 0.9.1 for playback, audio, seeking and synchronization. The standalone `alhazen-test` program uses the `pichouse-playback` library in `playback/`.
The `Playback` interface accepts commands and returns playback state, warnings and timestamped BGRA frames.
The adapter owns decoder selection, audio and timing. The client owns the window, rendering and controls.
To replace the engine, implement `Playback` and change the engine exports and dependencies in `playback/`.
The Linux build needs NASM, ALSA development files and the Rust toolchain.

    cargo build --release --locked --manifest-path alhazen-test/Cargo.toml
    alhazen-test/target/release/alhazen-test --stats

Drop a local video into the window or supply a path on the command line.
The program uses X11 or XWayland for file drops. Space pauses or resumes playback. M controls mute.
Use the timeline or the arrow keys to seek. **Save PNG** exports the current output frame beside the source file.
**Copy report** includes the active video backend, frame rate, playback rate, dropped frames, last seek and warnings.

The default output follows the window size. Use `--full` for source resolution or `--preview 1080` to limit the output height.
The engine can use the system FFmpeg executable as a fallback. Use `--no-ffmpeg` to disable it.
On Linux the test program registers Alhazen 0.9.1's VA-API decoder for HEVC. The report identifies it as `vaapi-hevc`.
Use `--stats --no-ffmpeg --no-audio` to test HEVC hardware playback independently of audio support.
Use `--software` to exclude hardware decoding. Software H.264 and HEVC playback requires FFmpeg on Linux.
Use `--no-audio` to disable audio. `--bench FILE` measures 30 seconds of real-time playback without display or audio.
Use `--licenses` to read the Alhazen notices and license.

## Video test (experimental)

The separate `video-test` program uses OxideAV. It does not change the photo library.
The rolling release excludes this experiment. To run it from source, use this command:

    cargo run --release --locked --manifest-path video-test/Cargo.toml

The default mode requires VA-API hardware decoding. It prefers AMD render nodes.
The host needs libva, a compatible driver and access to a render node in `/dev/dri`.
If hardware decoding fails, the program reports an error. Use `--software` to select CPU decoding.
The window and the report identify the decoder. Hardware measurements include the transfer of frames to system memory.

Drag an MP4 or MKV file into the window. Press Space to play or pause.
Drag the timeline to seek. The arrow keys move five seconds in either direction.
**Save PNG** writes the current frame beside the video. It does not replace existing files.
The program tests H.264 and HEVC video. It decodes AAC without sound.
The preview assumes limited-range BT.709 color. It does not apply HDR tone mapping or rotation metadata.

Use `--stats` or select **Stats** to display playback measurements. **Copy report** includes the measurements.
Use `--preview 1080` to limit the preview height to 1080 pixels. The player preserves the aspect ratio.
It samples the decoded frame before RGB conversion. **Save PNG** uses the preview resolution.
Use `--software --threads 4` to limit the software decoder to four threads.

The player averages frame submission rates and timings over the last 60 frames. **Play** resets the counters.
A late frame trails the playback clock by at least one frame interval.
A dropped frame leaves the display queue before the renderer draws it.
The worker time includes file access, decoding, and conversion. VA-API readback can include a wait for the GPU.
The upload time measures the OpenGL call on the CPU. The GPU can finish later.

Select **Benchmark** to decode up to 30 seconds or 3,600 frames and test five seeks.
Select **Copy report** to copy the results. Check error messages for private paths before you share them.
CPU use includes all process threads. Peak memory covers the full process lifetime.
For separate measurements, start a new process for each clip:

    video-test/target/release/video-test --bench FILE [SAMPLE.png]
    video-test/target/release/video-test --software --bench FILE [SAMPLE.png]

## Logging / troubleshooting

pichouse logs to the console (stderr). Verbosity is set by command-line flags on
the shipped binary:

    pichouse            # default: warnings and errors only
    pichouse -v         # info: scan start/end summaries
    pichouse -vv        # debug: per-directory DB timings + sidebar-reload breakdown
    pichouse -vvv       # trace: per-photo detail
    pichouse -q         # quiet: errors only
    pichouse --help     # show usage

The `-vv` level is the one to use when the UI stalls for several seconds while
scanning a new library folder. Every log line is tagged with the thread that
emitted it (`main`, `scan`, `enrich0`…), and operations log *before* they start,
so a freeze is easy to attribute: the last line before a stall names the thread
and the exact operation that hung (for example a `db lock: waiting for
connection` with no following `acquired`, or a `sidebar.reload: new_photos_count`
with no following timing). It also prints how long `collect_images` took,
per-directory `insert_batch` timings, a `sidebar.reload` breakdown
(`folder_counts`/`new_photos_count`/`va_counts`), and warns when acquiring the
shared database lock takes more than 200 ms — the usual cause of scan-time
freezes.

## Test

    cargo test

## Releases

Tagged releases (`vX.Y.Z`) publish prebuilt `linux/amd64` binaries
(`pichouse` and `ptr-sync`) as a
[GitHub Release](https://github.com/ScuttleSE/pichouse/releases). If you'd
rather build from source, see [Build and run](#build-and-run) above.

## License

pichouse's own source code is released into the public domain under the
[Unlicense](LICENSE) — do whatever you want with it.

This does **not** cover the third-party models the optional AI features
download at runtime (see [Facial recognition](#facial-recognition-local-optional)
and [Immich integration](#immich-integration-optional) above); nothing here
is shipped in the binary, but if you enable a feature and it downloads a
model, that model's own license applies to it:

- **YuNet** (face detection) — MIT
- **SFace** (face embedding) — Apache 2.0
- **Anime detector** (YOLOv8-nano, stylised faces) — MIT
- **CCIP CaFormer** (stylised face embedding) — OpenRAIL-M

pichouse's Rust dependencies each carry their own (permissive)
open-source licenses as well; see `Cargo.toml`.
