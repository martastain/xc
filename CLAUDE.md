# xc — context for Claude

Two-panel TUI file manager: Midnight Commander UX + a few yazi/oil features. Rust, ratatui 0.30
(use `ratatui::crossterm`, no direct crossterm dep). Owner is a long-time NC/TC/mc user.

## Build / test
- `cargo` lives in `~/.cargo/bin` (rustup); in Claude's shell prefix `export PATH=$HOME/.cargo/bin:$PATH`.
- `cargo test`, `cargo clippy`, `cargo build --release`.
- Manual UI check: run inside tmux and `tmux capture-pane -p` (zsh: wrap `tmux send-keys` in a function,
  zsh doesn't word-split variables).

## Docs to keep current
- `PLAN.md` — design, key map, what we don't do. New features live in GitHub issues, not in milestones.
- `docs/DECISIONS.md` — numbered decision log; append, don't rewrite history.
- `docs/M<n>.md` — specs of the finished milestones up to 1.0.0 (M5: config.toml and user menu reference).

## Layout
- `src/main.rs` — App, event loop, key handling, dialogs (Mode/Act).
- `src/panel.rs` — Panel: location, listing, sort, selection, quick search.
- `src/ops.rs` — local file operations (copy/move/delete) with progress + cancel.
- `src/shell.rs` — suspend TUI, run commands, Ctrl-O subshell with cwd follow.
- `src/ui.rs` — drawing, Catppuccin Mocha palette.
- `src/jobs.rs` — background jobs: thread + atomic progress + done channel.
- `src/archive.rs` — archive detect/index/list/extract/pack (untrusted input!).
- `src/preview.rs` — quick view; async `bat` highlighting + ANSI parser, hex dump.
- `src/sftp.rs` — own SFTP v3 client over `ssh -s` (or `rclone serve sftp --stdio` for rclone remotes), ControlMaster per host, `parse_remote`.
- `src/menu.rs` — F9 menu definitions, ~/.ssh/config host list.
- `src/input.rs` — `TextInput`: single-line editing shared by the command line and dialog fields.
- `src/form.rs` — multi-field dialogs (chmod/chown/links): items, focus, chmod octal↔checkbox sync.
- `src/vfs.rs` — `Endpoint` (Local | Sftp host) and `Vfs` (Local | Sftp session) for the copy engine.
- Tests: the ssh test in ops.rs runs only if `ssh -o BatchMode=yes localhost` works.
  The rclone test runs if `rclone` is installed (serves a local dir, no config needed).

## Conventions
- mc keybindings win; Esc+key == Alt+key. Don't steal mc keys for new features.
- Never lose data: confirm overwrites/deletes, clean up partial files on cancel/error.
- Archive entries are untrusted: reject absolute/`..` paths, never write through symlinks.
- Commit per finished step on `develop` (default branch; user asked for git); clear messages. Releases: the
  Release workflow (manual) fast-forwards `main`, tags `v<Cargo.toml version>` with x86_64 + aarch64 binaries, bumps develop.
- `shortcut:` comments mark known limits (list them with grep).
