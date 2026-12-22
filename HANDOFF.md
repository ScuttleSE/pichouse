# Handoff

## Current task

Port the GTK4 UI to GPUI until the GPUI build has feature parity. Then remove
GTK and merge to `main`.

## State

- Branch: `gpui`. Do not change `main`. CI does not run for `gpui`.
- The user tests release binaries on a different machine (Sway, Wayland).
  Build with `cargo build --release --bin pichouse-gpui`. The binary is
  `target/release/pichouse-gpui`. The user copies it by hand.
- The non-UI code is now a library crate (`src/lib.rs`). `src/prefs.rs`
  moved out of `src/ui/`. Both binaries use the library.
- The GPUI code is in `src/bin/pichouse-gpui/`. Read `GPUI_PORT.md` first.
  It has the conventions, the pitfalls, and the parity checklist.
- Phase 1 (core) is done and tested by the user. Open phase 1 items are in
  `GPUI_PORT.md`.
- A spike crate is in `spikes/gpui-grid/`. It is not part of the build.

## Next steps

1. Phase 2: the settings dialog and all panes (`src/ui/settings*.rs`,
   `ptrui.rs` settings tab). Use Sonnet subagents
   (`github-copilot/claude-sonnet-5.5`) for each pane, one file each. The
   lead agent edits `root.rs` and `main.rs` and commits.
2. Call `Grid::reload_settings` after settings change the grid keys.
3. Phases 3 to 6 as listed in `GPUI_PORT.md`.

## Open questions

- "Show source folder" showed an empty grid on the user machine. Ask for
  the `-vv` log lines `root: show folder` and `grid:`. The user said to
  ignore it for now.
- The machine needs Rust 1.100 or later and `libxkbcommon-x11-dev`. The CI
  runner needs the same before the merge.

## Working rules for this user

- Read `AGENTS.md`. Write in ASD-STE100 Strict.
- Get data before a fix. When two fixes fail, stop and ask for a test that
  separates the causes.
- Commit and push after each change on `gpui`.
