# Handoff

## Current task

Port the GTK4 UI to GPUI until the GPUI build has feature parity. Then remove
GTK and merge to `main`.

## State

- Branch: `gpui`. Do not change `main`. CI does not run for `gpui`.
- The user tests release binaries on a different machine (Sway, Wayland).
  Build with `cargo build --release --bin pichouse-gpui`. The binary is
  `target/release/pichouse-gpui`. The user copies it by hand.
- The non-UI code is a library crate (`src/lib.rs`). Both binaries use it.
- The GPUI code is in `src/bin/pichouse-gpui/`. Read `GPUI_PORT.md` first.
  It has the conventions, the pitfalls, and the parity checklist.
- Phases 1, 2 and 3 are done and tested by the user.
- Phase 4 part 1 is done and tested: People and Characters views
  (`facesview.rs`, `charactersview.rs`), sidebar People, Characters and
  Ignored sections, face grid sources, dialogs (`people.rs`,
  `characters.rs`), `groupsort.rs`.
- Phase 4 part 2 is tested. Phase 4 part 3 (scans, downloads, regroup) is
  written and builds. The user did not test it yet.
- Phases 4 and 5 are written and build. The user tests them next and
  reports bugs. Then phase 6 (remove GTK, CI) follows.
- The UI is dark. The user wants it to stay dark. `main.rs` sets the
  gpui-component theme to dark.

## Next steps

1. Phase 4 part 2. The lead agent writes these (own files):
   - Grid menu face actions (`gridmenu.rs`): assign to person or character,
     remove from person or character, assign faces one by one, Recent
     items, quick assign of one-face photos in normal albums, un-ignore in
     the Ignored view. The dialogs exist in `people.rs` and `characters.rs`.
     They are `#[allow(dead_code)]` in `main.rs` until they are used.
   - Face boxes in the grid and the viewer. A stylised box draws dashed.
     A click on a viewer box opens the assign dialog.
   - Scan badges in the grid cells and the sidebar rows.
   - After a dialog `on_done`, reload the sidebar.
2. Phase 4 part 3: face and character scans, model downloads, regroup.
   Connect the "not yet ported" buttons in `settings_faces.rs` and
   `settings_characters.rs`. Call `FacesView::set_new_counts` and
   `refresh` from the scan.
3. Phases 5 and 6 as listed in `GPUI_PORT.md`.

## Open questions

- "Show source folder" showed an empty grid on the user machine. The user
  said to ignore it for now.
- The CI runner needs Rust 1.100 or later and `libxkbcommon-x11-dev` before
  the merge.

## Working rules for this user

- Read `AGENTS.md`. Write in ASD-STE100 Strict.
- Tell the user the plan before you change files. Wait for "yes".
- Get data before a fix. When a cause is not clear, ask one question.
- Commit and push after each change on `gpui`.
- Use Sonnet subagents (`github-copilot/claude-sonnet-5.5`) for large
  self-contained files, one file each. Give them the GPUI_PORT.md rules.
  The lead owns `root.rs`, `main.rs`, `grid.rs`, `viewer.rs`, `sidebar.rs`,
  `gridmenu.rs`, and integrates, builds, and commits.
- Run `rm -rf target/debug/incremental` after a test cycle.
