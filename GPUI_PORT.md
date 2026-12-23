# GPUI port

The GPUI UI is in `src/ui/`. The port from GTK4 is complete and merged to
`main`. The GTK UI is removed. This file keeps the conventions, the pitfalls,
and the list of open items.

## Build and test

- Use Gitea Actions for builds and tests. Do not compile locally.
- Use `pichouse-linux-amd64` from the [rolling release](https://git.hemmalab.se/scuttle/pichouse/releases/tag/rolling) for desktop tests.
- The GPUI build needs Rust 1.100 or later and `libxkbcommon-x11-dev`.
- No display is available on the build machine. The user runs the binary on
  a different machine and reports the results.
- Do not commit from a subagent. The lead agent commits.

## Crates

- `gpui-kit` 1.1 re-exports GPUI 0.3 (`gpui_kit::*`, `gpui_kit::prelude::*`)
  and gpui-component (`gpui_kit::component`).
- Sources: `~/.cargo/registry/src/*/gpui-0.3.0`, `gpui-component-1.1.0`,
  `gpui-base-1.1.0`, `gpui_platform_linux-0.3.0`. Grep them for exact APIs.
  Do not guess an API.
- The non-UI code is the library crate `pichouse` (`src/lib.rs`): `db`,
  `model`, `prefs`, `thumb`, `scan`, `reconcile`, `edit`, `face`,
  `styleface`, `ai`, `immich`, `ptr`, `dedup`, `phash`.

## Conventions

- `crate::Shared` holds `lib: Arc<Library>`, `gen: Arc<thumb::Generator>`,
  and `prefs: Prefs`.
- A view is an `Entity<T>` with `impl Render`. A view talks to its parent
  with `cx.emit(Event)` and `impl EventEmitter<Event>`. The parent uses
  `cx.subscribe_in`.
- `root.rs` owns the layout and connects the views. Only the lead agent
  edits `root.rs`.
- Run slow DB queries and file work on `cx.background_executor().spawn`.
  Read the result in `cx.spawn(async move |this, cx| ...)`.
  Never block the UI thread with a full table scan or file decode.
- Long-running workers use `std::thread` and an `async_channel` back to the
  UI. See `bg.rs`.
- Images: convert RGBA to BGRA and make an `Arc<RenderImage>`
  (`thumbs::to_render_image`). Free a replaced image with
  `cx.drop_image(img, Some(window))`.
- Context menus: `gpui_kit::component::menu::{ContextMenuExt, PopupMenu,
  PopupMenuItem}`. See `gridmenu.rs`.
- Dialogs: `gpui_kit::component::WindowExt::open_dialog`. Make an Enter key
  press in a text input do the same as the OK button. See `gridmenu.rs`.
- The GPUI Wayland clipboard sends text only. Use `wl-copy` or `xclip` for
  images.
- Colors: window `0x1c1c1f`, panels `0x202024`, borders `0x303036`, text
  `0xdddddd`, muted text `0x888888`, selection `0x2f4f7f`, hover `0x2c2c33`,
  accent `0x4a90e2`, unconfirmed AI tag `0x6a8fc0`.
- Setting keys are the constants in `src/prefs.rs`. Use the same keys as the
  GTK UI, so both UIs share the settings.
- Write comments in short, plain, active-voice sentences.

## GPUI pitfalls (found the hard way)

- `img()` sets the image aspect ratio as a layout style. With `size_full()`
  in a box whose height does not resolve, the layout uses that ratio. A
  portrait image then gets a box taller than its cell. Add
  `.aspect_ratio(1.0)` (or explicit pixel sizes) to images in square cells.
- `group_hover` and `hover` redraw on a change only when the styled element
  has an `.id(...)`. Without an id, the style changes only at the next
  unrelated redraw.
- Prefer a pre-cut image (`grid_cell::make_crop`) to an oversized image at
  an offset inside a clipped box.
- A `cx.listener` handler from a popup menu runs inside the menu update.
  Emit an event or update another entity there. Do not block.
- Do not use `flex_wrap` for a fixed grid of cells. Float rounding can push
  a cell to a new row. Build explicit rows and floor the cell size.
- An `img()` that must fit inside a box: make it `.absolute().inset_0()`
  in a `relative()` box, so its aspect ratio cannot size the box.
- A settings window is a second GPUI window. `Root` subscribes to it with
  `subscribe_in` inside `main.update(...)` (see `Root::open_settings`).
- Never run a query that cannot use an index on the UI thread. A `LIKE`
  delete on the thumbnail DB took minutes (fixed in `db/thumbs.rs`).

## Parity checklist

Phase 1: core
- [x] Sidebar tree: albums, folders, virtual albums, New Files, Missing Files
- [x] Grid: virtual list, thumbnails, selection, keys, search by file name
- [x] Viewer: navigation, rotate
- [x] Enrichment, reconcile, refresh, full check, generate thumbnails
- [x] Grid menu: copy, show source folder, rotate, virtual album actions
- [x] Properties: Pic Info and Tags tabs
- [x] Sidebar menus: album, folder, virtual album, section rows
- [x] Sidebar drag and drop: folders to albums, album to album, photos to
      virtual albums
- [x] New folders tree (`nftree.rs`) and synthetic directory nodes
- [x] Sidebar expansion is saved in the DB
- [x] New Files view grouped by folder (`newfiles.rs`)
- [x] Tag entry with autocomplete (`tagentry.rs`)
- [x] Tag popover and tag icon on grid cells (`tagpopover.rs`)
- [x] `tag:` search
- [x] Grid crop focus on faces, hover fade, cell margin (`thumbpic.rs`)
- [x] Keyboard shortcuts (`shortcuts.rs`)

Phase 1 open items:
- [ ] Grid: hover fade (removed with the group hover change)
- [ ] Show source folder shows an empty grid on the user machine. Get the
      `-vv` log lines `root: show folder` and `grid:` first.
- [ ] Tag entry: keyboard navigation in the suggestion list.
- [x] Sidebar: resize the sidebar and select multiple folders or albums. See `HANDOFF.md` for pending desktop checks.
- [x] Sidebar: create one album per folder or one shared album for all selected folders.
- [ ] Sidebar: drop a folder on a virtual album. Remove album membership with a drop on the New folders header.
- [x] `nftree.rs` moved into `src/ui/`.

Phase 2: settings dialog and all panes.
- [x] Settings window (`settings.rs`), toolbar button, Ctrl+,
- [x] All panes ported. Untested on a display.
- [ ] Long jobs show "not yet ported": model downloads, face and character
      scans, regroup, PTR refresh and move, Immich connection test, Scan
      Thumbnails Now, Remove Empty Albums. Port them with their phases.
- [x] Smooth scroll (`smoothscroll.rs`): grid, sidebar, New Files, People,
      Characters. Mouse wheel only (line deltas). Untested.
Phase 3: editor, export, viewer extras, slideshow.
- [x] Slideshow (viewer, toolbar), export (grid menu, editor)
- [x] Edit tab in properties, crop overlay, view original. Untested.
- [x] Viewer face-box overlay (phase 4). Untested.
Phase 4: faces and characters.
- [x] People and Characters views, 3x3 group mosaic, sidebar sections,
      face grid sources, dialogs, group sort (part 1, tested)
- [x] Grid menu face actions, quick assign, Recent, un-ignore (part 2,
      `gridmenu_faces.rs`). Untested. Un-ignore does not regroup yet.
- [x] Face boxes in grid and viewer, scan badges (part 2,
      `faceboxes.rs`). Untested.
- [x] Scans, model downloads, regroup (part 3, `facescan.rs`,
      `stylefacescan.rs`). Untested. No auto scan after enrichment yet.
- [x] Sidebar menus and drag for person and character groups. Untested.
- [ ] Add **Add selected here** for person and character groups. Multiple selection currently covers folders and albums.
- [x] Alt-hover preview on face tiles (`altpreview.rs`). Untested.
- [ ] Face crops load for all tiles in an open section, not only visible ones.
      Low priority. The user sees no problem.
Phase 5 (all written, untested):
- [x] AI tagging (`aitag.rs`, Tools menu), tag manager (`tagmanager.rs`)
- [x] Rules editor (`vrules.rs`, virtual album menu "Edit Rules…")
- [x] Duplicate finder (`dedup.rs`, Tools menu, results in the center)
- [x] Folder watcher (`watcher.rs`), album and folder face scan (sidebar)
- [x] Path tooltip with Shift (`pathtip.rs`)
- [x] PTR jobs and lookup (`ptrjobs.rs`), PTR tags in the tag dialog and
      the grid menu
- [x] Immich (`immich.rs`, `immich_media.rs`): sidebar section, remote grid
      source (`Source::Remote`, negative photo ids), upload, sync, album to
      local, connection test
- [x] Settings leftovers: Scan Thumbnails Now, scan after adding a root,
      Remove Empty Albums
- [ ] Not ported: progress bars (status text only), autoupload of files
      that the watcher finds, AI tag button in the properties panel.
Phase 6: [x] GTK removed, binary renamed to `pichouse`, merged to `main`.
