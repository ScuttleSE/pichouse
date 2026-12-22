# Handoff

## Current task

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
