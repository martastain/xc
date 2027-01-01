# xc — design and key map

Two-panel file manager. Midnight Commander UX, a few yazi/oil features. Rust + ratatui, std threads (no tokio).

## Principles
- mc keybindings by default; muscle memory beats config.
- Every function key also works as Esc+digit (Esc 1..0).
- Never block the UI: file operations, archive indexing and remote listings run on threads; local listings are read directly.
- Reuse system tools where they're better (ssh, rclone, bat, zoxide, $EDITOR, $PAGER).
- Theme: Catppuccin Mocha, single colors can be overridden in config.toml ([docs/CONFIG.md](docs/CONFIG.md)).

## Architecture
- `Loc` enum = where a panel is: local dir, archive (read-only) or sftp host (ssh, or rclone serving sftp).
- Panel = (location, listing, cursor, selection, sort).
- `Vfs` enum (local | sftp session) = the filesystem calls of the copy/move/delete engine, which works on any pair
  of them. Archives have their own code: extract to local, pack from local.
- Jobs: a thread each, with progress and cancel. Errors are collected and shown at the end.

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
  (.zip, .tar, .tar.gz, .tar.xz, .tar.zst, .tar.bz2). Default target: other panel.
- Enter on a local archive (same formats, .jar too) = browse inside. F5 out of it = extract.
- F3/F4 on a remote file (F3 also inside archives): fetched in the background, opens when ready; F4 uploads it back if changed.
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
- Ctrl-X prefix (mc): c chmod, o chown, l hard link, s symlink, v relative symlink.
- Ctrl-X r (not in mc): bulk rename in $EDITOR (tagged files, else the whole dir; one name per line).

## Not doing
- Hotlist (mc Ctrl-\): `z`/`zi` via zoxide covers it.
- Image previews.
- Configurable keys: mc keys are the point.
- Writing into archives (pack/extract only).
- mc's persistent live subshell.

## Known limits
Small ones are marked `shortcut:` in the code.
- Remote panels: no browsing of archives (copy them to a local panel first), no packing, no extracting straight to a
  remote, no change watching (Ctrl-R reloads), quick view shows metadata only.
- rclone panels: no command line or Ctrl-O, no symlinks.
- F5/F6 to a typed `host:path` needs a connection to that host; open it once with `cd host:`.
- chown and hard links are local only. Recursive chown runs on the UI thread; chmod isn't recursive.
- Overwriting is confirmed once per copy; files inside merged dirs are then replaced without asking.
- Pipes, sockets and devices aren't copied or packed (reported); moving them within one filesystem works.
- The ssh connection stays open for 10 minutes after quitting (ControlPersist), so reconnecting is instant.
