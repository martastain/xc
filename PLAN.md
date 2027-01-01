# xc — design and key map

Two-panel file manager. Midnight Commander UX, a few yazi/oil features. Rust + ratatui, std threads (no tokio).

## Principles
- mc keybindings by default; muscle memory beats config.
- Every function key also works as Esc+digit (Esc 1..0).
- Never block the UI: dir reads and file ops are async tasks.
- Reuse system tools where they're better (ssh, $EDITOR, $PAGER, zoxide, fd).
- Theme: Catppuccin Mocha, single colors can be overridden in config.toml.

## Architecture
- `Vfs` trait: list, stat, read stream, write stream, mkdir, rename, remove.
  Backends: `local`, `archive` (zip, tar, tar.gz/xz/zst; read-only), `sftp`.
- Panel = (vfs backend, path, listing, cursor, selection, sort).
- Copy/move engine works on any pair of backends (local↔sftp, archive→local…).
- Task manager: background jobs with progress, cancel, error prompts.

## Command line
- `$SHELL -c` in the active panel's dir; TUI suspends, waits for a key, refreshes.
- Ctrl-O: interactive `$SHELL` in cwd; on exit the panel follows the shell's final dir.
- Remote (sftp) panel: command runs on the host via `ssh host 'cd <dir> && <cmd>'`.
- Archive panel: command runs in the dir that contains the archive.
- Alt-Enter (Ctrl-Enter where the terminal sends it): insert name; Alt-A / Alt-Shift-A: insert path.

## Keys (beyond mc defaults)
- Sort (Total Commander style, repeat = reverse): Ctrl-F3 name, Ctrl-F4 ext,
  Ctrl-F5 mtime, Ctrl-F6 size. Sort order also in the F9 menu (Left/Right) for terminals that eat Ctrl-F*.
- Quick search: Ctrl-S / Alt-S (mc). Alt-P/Alt-N = command history (mc), Alt-A = put path.
- Pack selection/current dir: Alt-F5 (Total Commander) → dialog with target name; format from extension
  (.zip, .tar.gz, .tar.xz, .tar.zst). Default target: other panel.
- Enter on archive = browse inside. F5 out of it = extract.
- Enter on a plain local file = xdg-open (default app from mime associations); F3 fallback without a display.
- Mouse: click = cursor, double-click = Enter, right-click/drag = mark, header click = sort, wheel scrolls; Shift+drag selects text.
- Mouse in dialogs/F9 menu: buttons, list rows, menu titles/items, cursor in fields; click outside closes.
- `cd name:path` on an rclone remote (S3 etc.) = remote panel via `rclone serve sftp --stdio`; also in F9 → SFTP / rclone link.
- F9 pull-down menu (mc layout); Left/Right → SFTP link… picks from the last 20 used connections, then ~/.ssh/config hosts and rclone remotes.
- Ctrl-Q quick view (replaces the other panel; Tab focuses it, arrows/PgUp/PgDn/Home/End/Space/b scroll it, mouse wheel too). Alt-J jobs list (Del cancels). Alt-K key bar. Alt-I: other panel shows this dir (mc).
- Alt-. hidden files (both panels, like mc) and Alt-K key bar are remembered across restarts (`$XDG_STATE_HOME/xc/state`).
- SFTP: `cd sftp://host/path` or `cd host:path` on command line; hosts from ~/.ssh/config.
- `z words` / `zi` on the command line: zoxide jump / fzf pick; xc feeds every local cd to `zoxide add`.
- F2 user menu: built-ins (pack, diff, du) + `[[menu]]` from config.toml; mc macros %f %d %s %t (uppercase = other panel).
- F5/F6 with one item prefill `<other dir>/<name>` (rename while copying/moving); Shift-F5/F6 (mc): copy/rename in this dir, name prefilled.
- Ctrl-Space (mc): size of the dir under the cursor (or of the tagged dirs); measured in the background, shown in the Size column and counted in the selection total.
- Ctrl-X r: bulk rename in $EDITOR (tagged files, else the whole dir; one name per line).

## Milestones (all done, released as 1.0.0)
New features are tracked in [GitHub issues](https://github.com/martastain/xc/issues), not here.

1. ✅ **Core** — panels, navigation, quick search (Ctrl-S), selection (Ins, Shift-Up/Down, +, -, *),
   F3 view, F4 edit, F5 copy, F6 move, F7 mkdir, F8 delete, F10 quit, command line,
   Ctrl-O, sort keys, Esc+digit, Catppuccin, `notify` auto-refresh. Local fs only; all fs access lives in ops.rs + panel.rs, to become the Vfs trait in M2.
2. ✅ **Async + archives** — task manager with progress, quick view (Ctrl-Q: text w/ syntax
   highlight, dir tree, archive listing, metadata), archive backend, pack (Alt-F5).
3. ✅ **SFTP** — own SFTP v3 client over system ssh (config, agent, ProxyJump, ControlMaster); rclone remotes too.
4. ✅ **Attributes & links** (mc Ctrl-X): chmod (C-x c), chown (C-x o), hard link (C-x l), symlink (C-x s),
   relative symlink (C-x v). Spec: docs/M4.md.
5. ✅ **Extras** — oil-style bulk rename in $EDITOR, `z`/`zi` jump via zoxide,
   TOML config (`~/.config/xc/config.toml`: colors), user menu (F2). Spec: docs/M5.md.

## Not doing (for now)
- Hotlist (mc Ctrl-\): `z`/`zi` via zoxide covers it.
- Image previews.
- Configurable keys: mc keys are the point.
- Writing into archives (pack/extract only).
- mc's persistent live subshell.
