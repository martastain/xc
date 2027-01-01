# Decisions

Append-only log. Format: number, date, decision, why.

## M1 (2026-12-02)
1. **Rust + ratatui, no tokio.** Same stack as yazi; std threads are enough for blocking fs syscalls.
2. **Command line = `$SHELL -c` per command, Ctrl-O = interactive `$SHELL`.** No mc-style persistent
   subshell. The panel follows the subshell's final cwd via an exit hook (bash rcfile, zsh ZDOTDIR shim,
   fish `-C`).
3. **`cd` is handled by xc**, not the shell, because it has to move the panel.
4. **Keys: mc first.** Alt-P/N = history, Alt-S/Ctrl-S = quick search, Alt-A = put path. That pushed
   the sort menu to F9 and pack to Alt-F5 (TC). Sorting = Ctrl-F3..F6 (TC), same key again reverses.
5. **Overwrites are confirmed up front, top level only.** Files inside merged dirs are overwritten silently.
6. **Catppuccin Mocha, hardcoded.** Other flavors come with the config file (M4).

## Post-M1 feedback (2026-12-02)
7. **Backspace never changes dir.** It deleted chars and then jumped up a dir once the line was empty. Use Ctrl-PgUp or `..`.
8. **Esc+key == Alt+key in general** (mc semantics), not just Esc+digit. The pending Esc expires after 1.5s.
9. **Keybar hidden by default**, Alt-K toggles it.

## M2 (2026-12-02)
10. **Location enum instead of a Vfs trait object.** `Loc::Local(path)` | `Loc::Archive(index, inner)`;
    M3 adds `Loc::Sftp`. Three backends don't justify dyn dispatch; a match per operation is easier to read.
11. **Archives are read-only and indexed in memory.** Entering an archive reads its whole index once
    on a background thread. Listings come from the index; extraction re-reads the archive (tar is
    sequential, so one pass extracts everything requested).
12. **Codecs via crates, not system `tar`/`unzip`.** Parsing `tar -tv` output depends on the locale; crates give
    exact metadata and progress. zip, tar, flate2, xz2, zstd, bzip2.
13. **Background jobs = std thread + shared atomic progress + done channel.** Errors don't stop a job:
    it skips and reports at the end (mc asks per error; that would block a background job).
    Cancel removes the partial file. Quitting cancels running jobs and waits for them.
14. **Own copy loop instead of `fs::copy`**, so we get byte progress and cancel. Keeps mode and mtime.
    Gives up `copy_file_range`/reflink speed; revisit if copying on btrfs/xfs feels slow.
15. **Quick view replaces the inactive panel** (TC/mc). Text is syntax-highlighted with syntect (bundled
    `base16-mocha.dark` theme, since there's no Catppuccin theme bundled). Binary files get a hex dump. Shows top of file only; F3 for more.
16. **Pack defaults to `.tar.gz`**; the format comes from the extension typed. With nothing selected (cursor on
    `..`) it packs the current directory itself.

## Post-M2 feedback (2026-12-02)
17. **Quick view highlights with the user's `bat`, falling back to plain text** (replaces syntect from #15).
    It follows the user's own bat theme/config, highlights more languages, and the binary is smaller. bat runs on a thread:
    plain text shows at once, then bat's ANSI output (parsed by a small SGR parser) replaces it if the
    cursor is still on that file. Backgrounds from bat are ignored to keep the terminal's.
18. **git repo, branch `main`.** `target/` ignored.
19. **Command line runs `$SHELL -i -c` for zsh/bash** so aliases and functions from .zshrc/.bashrc work.
    Costs ~90 ms of rc startup per command (measured), unnoticeable next to running a command. A persistent
    mc-style subshell would avoid that but is much more machinery; revisit only if startup gets slow.

## M3 (2026-12-02)
20. **Own SFTP v3 client over `ssh -s host sftp`** instead of a crate. libssh2/russh don't read
    ~/.ssh/config (aliases, ProxyJump, IdentityFile); `openssh-sftp-client` does, but it is tokio-async
    and we're sync threads. SFTP v3 is small and frozen; the client is a few hundred lines with tests
    against the real sftp-server binary.
21. **ControlMaster per host, one sftp session per user (UI, each job).** Auth happens once; sessions are
    cheap; a big transfer never blocks browsing.
22. **Auth prompts on the real terminal.** Try BatchMode first, fall back to a suspended-TUI interactive ssh.
    We never handle passwords ourselves and never touch known_hosts.
23. **Pipelined transfers** (64 × 32 KiB in flight). Without it, SFTP is latency-bound.
24. **Generic copy engine over a `Vfs` enum** (Local | Sftp session). Keeps decision 10 (enums, no trait
    objects); one engine for every direction instead of per-direction code paths.
25. **Remote listing is async; local stays sync.** Local is fast and sync avoids flicker; the network isn't.

## Post-M3 feedback (2026-12-02)
26. **F9 = mc-style pull-down menu** (Left / File / Command / Options / Right); the user reaches for F9
    out of mc habit, e.g. to open an SFTP link. Sort order moved into the Left/Right menus (Ctrl-F3..F6
    stay). "SFTP link…" lists concrete `Host` names from ~/.ssh/config plus "Other host…" for typing
    an address. Menu items that equal a key are dispatched as that key, so there is one code path per action.
27. **Enter on a plain local file = `xdg-open`**, detached in its own process group (the app outlives
    xc, its output doesn't mess up the TUI). Order stays mc-like: dir → archive → executable → xdg-open.
    Without DISPLAY/WAYLAND_DISPLAY (xc over ssh) xdg-open would take over the terminal, so Enter falls back to F3.
    Archive and remote files also fall back to F3 for now (opening them would need a temp copy that outlives xc).
28. **Mouse is captured** (user's call): click = cursor + activate panel, double-click (400 ms) = Enter,
    right-click = mark (TC), wheel = move cursor by 3. Dialogs/menus stay keyboard-only for now.
    Text selection in the terminal needs Shift+drag. Capture is turned off while suspended (subshell, pager).
    Kitty drag-and-drop (newer yazi) noted for later; not now.
29. **Mouse follow-ups.** The event loop drains every queued event before redrawing: crossterm's capture
    reports all motion, and one redraw per motion event made clicks feel laggy. Right-drag marks/unmarks
    rows as it passes (mc; the state comes from the first row), scrolling at the panel edges. Header click
    sorts by Name/Size/Modified, again = reverse (Ext stays on Ctrl-F4). A click anywhere on a panel activates it.
30. **Reclaim the terminal after every child.** `$SHELL -i -c` (needed for aliases) makes zsh take the
    tty's foreground process group; after e.g. "command not found" it doesn't give it back, and xc got
    stopped ("suspended (tty output)", user had to `fg`). After each command/suspend xc calls
    `tcsetpgrp(stdin, getpgrp())` with SIGTTOU ignored. Adds the `libc` crate (already in the tree).
31. **rclone remotes (S3, R2, GCS, Drive, …) via `rclone serve sftp --stdio <remote>:`.** The SFTP client
    and the whole copy engine are reused unchanged; `Host` gets an `rclone` flag (no ControlMaster, each
    session is its own rclone process). `cd name:path` opens a remote when `name` is in `rclone listremotes`;
    that wins over an ssh host of the same name (shortcut). F9 "SFTP / rclone link…" lists remotes as `name:`.
    `--dir-cache-time 0s`, because jobs run in other rclone processes and the panel must see their changes.
    No command line / Ctrl-O there (no shell), no symlinks (rclone reports "operation unsupported").
    Chosen over a native S3 client: ~60 lines instead of ~1000, more backends, rclone's S3-compat fixes.
32. **rclone panels are rooted at the bucket.** `cd remote:bucket/x` serves `remote:bucket` and opens `/x`
    (title/address `remote:bucket:/x`). Reason: rclone's VFS resolves every path from its root, and a
    bucket-scoped token (typical on R2) can't list the account root, so `remote:` + path gave "file does not exist"
    while `rclone ls remote:bucket` worked. Cost: such a panel can't go above the bucket (`cd remote:` for that).
33. **Every SFTP reply has a 60 s deadline.** Seen in the wild: rclone's TLS connection to R2 stalled (unacked
    Send-Q) after a network blip; the UI session waited forever while holding its mutex, every later listing
    thread and then the main thread (connect → realpath) queued behind it, and xc froze. Now read_packet polls
    with a timeout; a timed-out session is marked dead (stream out of step), with_ui drops it (kills the child)
    and reconnects next time. rclone also gets `--timeout 20s --contimeout 10s` so it retries stalled HTTP
    itself first. Remaining shortcut: connect() still runs realpath on the UI thread, so a stuck link can
    freeze the UI for up to 60 s (not forever). [fixed by 34]
34. **Visible loading + async connect.** A remote panel that is loading shows a spinner in its title, dims
    the stale listing, and says `⠋ loading host:/path` in the status line (loop ticks at 100 ms while
    loading). connect() no longer runs realpath on the UI thread: the typed path goes to the loader thread,
    which resolves it first. Still sync: starting the ssh ControlMaster (needs the terminal for prompts).
35. **Dialogs: shared text input + buttons.** `input::TextInput` (text + byte cursor) is used by the command
    line and every dialog field: Left/Right, Ctrl-Left/Right and Alt-B/F word jumps, Backspace/Delete,
    Ctrl-W; dialogs also get Home/End, Ctrl-A/E/U/K (the command line leaves Home/End/Ctrl-U to the panel).
    Fields scroll horizontally and use the real terminal cursor. Input/Confirm/Message dialogs draw mc-style
    `[ OK ] [ Cancel ]` / `[ Yes ] [ No ]` buttons; the UI records their rects and a click sends the key the
    button stands for (Enter/Esc/y/n), so there's still one code path per action. Confirm has button focus
    (Tab/arrows; Enter activates the focused one, default Yes as in mc). Groundwork for the chmod/chown/
    symlink dialogs, which will need multi-field focus (not built yet).
36. **Mouse in menus and dialogs.** The UI records click targets for the open dialog/menu (`App.hits`,
    `Hit::{Key, Row, Top, Field, Inside}`); the first rect that contains the click wins. Buttons send their key,
    list rows (hosts, sort, F9 items) select and activate, Jobs rows only select (buttons: Cancel job / Close),
    F9 titles switch menus, a click in a text field moves the cursor, a click outside the dialog = Esc.
    Wheel = Up/Down. Everything still routes through `App::key`, so mouse and keyboard can't diverge.
37. **Forms for multi-field dialogs (M4).** `form::Form` = items (Note, Text, Check with a row, Button) + focus +
    `Kind` (what it's for). Keys: Tab/arrows move focus, Space toggles, Enter = OK (or the focused button), Esc.
    Mouse via `Hit::Item(i, skip)`. Drawing reuses the dialog field/button helpers (`draw_field`,
    `draw_buttons`). Ctrl-X is a prefix like mc (c/o/l/s/v, with or without Ctrl on the second key); the same
    commands sit in the F9 File menu as `Cmd::CtrlX`. Ops on the UI thread for now: they're single syscalls.
38. **Persisted UI state.** Per-panel show-hidden and the key bar toggle live in `$XDG_STATE_HOME/xc/state`
    (default `~/.local/state/xc/state`), plain `key=value` lines, read at startup, written on quit. State, not
    config: XDG says toggles the user flips go under state. Unknown keys are ignored and write errors are
    ignored on purpose (a forgotten toggle isn't worth an error on exit). A crash loses that session's toggles.
39. **Show-hidden is global.** Alt-. now flips both panels (mc's option is global too), so the state file keeps
    one `hidden=` value instead of left/right (amends 38).
40. **Fuzzy jump = zoxide, optional.** `z`/`zi` are intercepted on the command line like `cd` (they're shell
    functions, so `sh -c` never ran them). `z` uses `zoxide query` (no terminal needed), `zi` suspends the TUI
    for `zoxide query -i`. Every local cd via `App::go` spawns `zoxide add` in a thread (status() reaps it), so
    the ranking learns from xc too. No zoxide → message for z/zi, add silently skipped. No fd/fzf fallback.
41. **Bulk rename (Ctrl-X r).** Oil-style: names one per line in a temp file, `$EDITOR`, line N = new name of
    file N. `ops::rename_plan` refuses the whole edit (nothing renamed) on a changed line count, empty/`.`/`..`/
    `/` names, duplicates, or a target that exists outside the set; then a Confirm lists the changes.
    `ops::rename_apply` moves everything to `.xc-rename-<pid>-<i>` first and then to the final names, so swaps
    and cycles work; it re-checks each target right before the rename (fs::rename would replace), and puts a
    file back under its old name if it can't reach the new one. Local only; non-UTF-8/newline names refused.
42. **No hotlist.** zoxide (`z`/`zi`, fed by every local cd) covers jumping to frequent dirs, so mc's Ctrl-\
    hotlist is dropped. Gap: zoxide only knows local paths; remote panels are reached with `cd host:path`
    (command history, Alt-P) or F9 → SFTP link.
43. **Config = TOML, `toml` crate without serde derive.** `$XDG_CONFIG_HOME/xc/config.toml`, parsed into a
    `toml::Table` and read by hand (`config.rs`), so no derive macros and clear per-key error messages. Problems
    become startup notices; the rest of the file applies. `[colors]` overrides the 14 palette entries; the
    palette moved from `ui.rs` consts to `config::pal()` (a `OnceLock`, set once at startup). Colors parse via
    ratatui's `Color: FromStr`. Config (what the user writes) stays apart from state (`$XDG_STATE_HOME`, #38).
44. **User menu (F2) from config.toml.** Items = built-ins (`Run::Pack` reuses the Alt-F5 dialog; diff, du as
    shell commands) followed by `[[menu]]` entries (key, label, cmd), so it's useful with no config and the
    user only adds. mc's macro letters (%f %d %s %t, uppercase = other panel) with every value shell-quoted;
    `%s` is how commands act on the selection. Commands go through the same path as the command line
    (`exec_line`: cd/z built-ins, local shell, ssh on remote panels) but skip history. No `%{prompt}`,
    conditions or per-dir menus yet: add when a real item needs them.
45. **Branches, versions, releases (as nebula).** `develop` is the default branch; `main` = released code.
    Version lives in Cargo.toml (`xc --version` prints it). The manual *Release* workflow fast-forwards main to
    develop (refuses if the tag exists or main diverged), and the push to main tests, builds a glibc
    x86_64-linux binary and publishes release `v<version>` with generated notes. Unlike nebula it then bumps
    the patch version on develop (only if develop still has the released version), so the next release
    needs no manual step; bump minor/major by hand. `check.yml` runs clippy (-D warnings) + tests on develop/PRs.

46. **F5/F6 prefill the name for a single source; Shift-F5/F6 copy/rename in place (mc).** One file/dir →
    the target field is `<other dir>/<name>`, so renaming on the way is a small edit; Shift-F5/F6 prefill
    just the name (relative = this dir), with several tagged they prefill this dir. A single source whose
    target's last component equals its own name means that exact target, not "into the dir of that name":
    otherwise the unchanged prefill onto an existing `dir/foo` would make `dir/foo/foo`. It merges instead
    (after the overwrite confirm), as F5 to the bare dir always did.

47. **Enter runs a file only if it is a program, not just exec-flagged.** Samba/FAT/NTFS mounts set the x bit
    on everything, so a video would be "executed". Exec bit + ELF magic or `#!` → run; anything else goes to
    the association (xdg-open, F3 without a display). Content check instead of `xdg-mime`: scripts have an
    association too (an editor), and it costs one 4-byte read with no subprocess.

48. **Recent connections in the SFTP link dialog.** The last 20 successful connections (from the dialog or `cd`)
    come first, before ~/.ssh/config hosts and rclone remotes (no duplicates). One entry per connection (user,
    host, port; for rclone also the bucket), without the path: otherwise one host with many paths would push out
    the others. Kept in `$XDG_STATE_HOME/xc/recent`, apart from `state` and written on connect instead of on exit,
    so parallel xc instances don't lose each other's entries.

49. **Releases also have an aarch64-linux binary.** Built and tested natively on GitHub's `ubuntu-24.04-arm`
    runner (free for public repos), so no cross toolchain for the bundled C libraries. Each architecture builds
    in a matrix job; one release job then publishes both, so a failed build releases nothing. `check.yml` runs on
    both too, to catch ARM breakage before main moves. `install.sh` picks the binary by `uname -m`.

50. **F3/F4 on remote and archived files fetch in a job, then open.** The job uses its own sftp session, so
    browsing that host goes on. The file opens by itself only if no key or click came since F3/F4; otherwise xc asks,
    so the pager never takes over the screen mid-typing. Each file gets its own 0700 temp dir, removed when done.
51. **F4 uploads in place, and keeps the edit until the upload succeeded.** On failure or cancel the error shows
    where the edited copy is (after quitting: on stderr). Not temp file + rename: that would change the owner and
    break hard links without SFTP telling us. So a cut upload can leave the remote file incomplete, with the
    full version kept locally. F3/F4 on a file whose upload is still running is refused.
52. **Ctrl-Space measures in a job** with its own session; each dir's size appears when it's done (spinner until then)
    and is dropped if the panel has left the dir. Unreadable dirs are reported instead of silently counting as 0.
    The walk uses the attributes the listing already returns instead of a stat per file, which over SFTP was a
    round trip each.

53. **1.0.0: milestones closed, features move to GitHub issues.** All five milestones are done and xc is in daily
    use. Dir compare is issue #1, theming (not only Catppuccin flavors) issue #2. Configurable keys are dropped.
    The milestone specs (`docs/M2.md`–`M5.md`) are removed, git history has them; the config and user menu reference
    moved to `docs/CONFIG.md`, known limits to `PLAN.md`. License: MIT.

54. **File change events reload local panels only, and are drained every tick.** A download into a watched dir
    queues an event per write. Handling one per tick and reloading the remote panel each time kept its spinner going
    long after the download, with listing threads piling up. Remote panels reload when a job ends or on Ctrl-R.
    Listing results are matched by an app-wide generation number, so Ctrl-U during a load doesn't lose them.

## After 1.0.0 (2027-01-01)
55. **An existing target is replaced by rename, once the copy is complete.** F5/F6 write to `.xc-part-<pid>-<time>` next
    to it, so a failed or cancelled overwrite no longer costs the old file. A symlink target stays a link and the file
    behind it is replaced. Locally the old owner is kept when permitted; hard links to the old file keep the old content, and
    the target's directory must be writable. New files are still written in place, and F4 uploads too (51).
    Copying something onto or into itself is checked by inode (local) or resolved path (SFTP), not by the typed path.
    Pipes, sockets and devices are skipped and reported: opening one can block forever.
56. **SFTP: don't trust names, closes or silence.** A listing with a name that isn't a plain file name fails (it could write
    outside the target dir), repeated names are dropped. The status of CLOSE counts as part of the upload (rclone backends
    often store the file only then). Only "not found" means a target doesn't exist; any other error stops F5/F6
    before the job, since a dead connection used to skip the overwrite question. Remote commands run as
    `cd <dir> || exit; <cmd>`, so nothing runs in the home dir when the dir is gone.
57. **Packing reports everything it leaves out, and a tar entry is exactly as long as its header says.** Unreadable dirs
    used to be skipped silently. A file that grows while being packed is cut at its first size, one that shrinks is filled
    up with zeros and reported; either way the archive stays readable. Cancel isn't `ErrorKind::Interrupted` any more:
    `io::copy` retries on that, so a cancelled pack never ended. Zip link targets are read as bytes, at most 4096.
58. **Everything xc puts in the temp dir goes into a `TmpDir`** (0700, never an existing dir), including the startup files of the
    Ctrl-O shell.
