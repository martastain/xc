# xc — context for Claude

Two-panel TUI file manager: Midnight Commander UX + a few yazi/oil features. Rust, ratatui 0.30
(use `ratatui::crossterm`, no direct crossterm dep). Owner is a long-time NC/TC/mc user.

## Build / test
- `cargo` lives in `~/.cargo/bin` (rustup); in Claude's shell prefix `export PATH=$HOME/.cargo/bin:$PATH`.
- `cargo test`, `cargo clippy`, `cargo build --release`.
- Manual UI check: run inside tmux and `tmux capture-pane -p` (zsh: wrap `tmux send-keys` in a function,
  zsh doesn't word-split variables).

## Docs to keep current
- `PLAN.md` — design, key map, what we don't do, known limits. No roadmap here, see *Planning*.
- `docs/DECISIONS.md` — numbered decision log; append, don't rewrite history.
- `docs/CONFIG.md` — config.toml and F2 user menu reference.
- `README.md` — goals, non-goals, tools. Keys are also in `HELP` (app/keys.rs, F1).

## Planning
- New features, bugs and milestones are tracked on GitHub (https://github.com/martastain/xc/issues, `gh issue list`),
  not in md files. Milestones = GitHub milestones.
- Commits that finish an issue say `Closes #<n>`. Decisions made on the way still go to `docs/DECISIONS.md`.
- "M1"–"M5" in the decision log are the milestones before 1.0.0; their specs are in the git history (`docs/M*.md`).

## Layout
- `src/main.rs` — modules, `--version`, start.
- `src/app/mod.rs` — App (Mode/Act/Hit), event loop, results of background work. Its methods are split by job:
  `app/keys.rs` keyboard + F9 commands, `app/mouse.rs`, `app/actions.rs` copy/pack/rename/chmod/links,
  `app/nav.rs` cd, connect, Enter, command line, `app/fetch.rs` F3/F4 on non-local files + `TmpDir`.
- `src/state.rs` — remembered toggles and recent connections.
- `src/panel.rs` — Panel: location, listing, sort, selection, quick search.
- `src/ops.rs` — copy/move/delete/measure over any pair of endpoints, with progress + cancel; fetch/store for F3/F4.
- `src/shell.rs` — suspend TUI, run commands, Ctrl-O subshell with cwd follow.
- `src/ui/mod.rs` — drawing: panels, jobs, quick view; `ui/dialog.rs` dialogs, forms, F9 menu.
- `src/config.rs` — config.toml: palette (Catppuccin Mocha by default) and user menu entries.
- `src/jobs.rs` — background jobs: thread + atomic progress + done channel.
- `src/archive.rs` — archive detect/index/list/extract/pack (untrusted input!).
- `src/preview.rs` — quick view; async `bat` highlighting + ANSI parser, hex dump.
- `src/sftp/` — own SFTP v3 client over `ssh -s` (or `rclone serve sftp --stdio` for rclone remotes): `wire.rs` packets,
  `session.rs` requests and fs calls, `stream.rs` pipelined file reader/writer, `host.rs` ControlMaster per host, rclone,
  `parse_remote`; `testing.rs` canned server replies for tests.
- `src/menu.rs` — F9 menu definitions, ~/.ssh/config host list, user menu macros.
- `src/input.rs` — `TextInput`: single-line editing shared by the command line and dialog fields.
- `src/form.rs` — multi-field dialogs (chmod/chown/links): items, focus, chmod octal↔checkbox sync.
- `src/vfs.rs` — `Endpoint` (Local | Sftp host) and `Vfs` (Local | Sftp session) for the copy engine.
- Tests: the ssh test in ops.rs runs only if `ssh -o BatchMode=yes localhost` works.
  The rclone test runs if `rclone` is installed (serves a local dir, no config needed).
  The protocol tests in sftp/session.rs need `/usr/lib/openssh/sftp-server`. Tests that can't run skip and count as passed.

## Conventions
- mc keybindings win; Esc+key == Alt+key. Don't steal mc keys for new features.
- Never lose data: confirm overwrites/deletes, clean up partial files on cancel/error.
  Keep an edited copy until its upload succeeded.
- Archive entries are untrusted: reject absolute/`..` paths, never write through symlinks.
- Split files by job when they pass ~500 lines of code (tests not counted; they stay next to their code).
  A module with submodules is `<name>/mod.rs`, not `<name>.rs` next to the directory.
- Commit per finished step on `develop` (default branch; user asked for git); clear messages. Releases: the
  Release workflow (manual) fast-forwards `main`, tags `v<Cargo.toml version>` with x86_64 + aarch64 binaries, bumps develop.
- `shortcut:` comments mark known limits (list them with grep).
