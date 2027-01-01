# xc

Two-panel TUI file manager for Linux: Midnight Commander keys, plus SFTP and rclone remotes, archive browsing,
zoxide jumps and bulk rename in `$EDITOR`.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/martastain/xc/main/install.sh | sh
```

This puts the latest release into `~/.local/bin`; rerun it to update. Or grab a binary (x86_64, aarch64) from
[Releases](https://github.com/martastain/xc/releases), or build it yourself:

```bash
cargo install --git https://github.com/martastain/xc
```

## Use

Run `xc`. **F1** lists the keys, **F9** opens the menu, **F10** quits. If your terminal eats the function keys,
Esc+digit works too.

- **Remote panels:** `cd host:path`, `cd sftp://user@host:port/path` or `cd remote:path` (rclone) on the command
  line, or F9 → Left or Right → *SFTP / rclone link* to pick a recent or configured host.
- **Archives:** Enter on a local zip or tar (plain, gz, bz2, xz, zst) browses it, F5 copies files out, Alt-F5
  packs.
- **Jumping:** `z words` and `zi` on the command line.
- **Bulk rename:** Ctrl-X r opens the names in `$EDITOR`, one per line.

Colors and your own F2 menu commands go to `~/.config/xc/config.toml`; see [docs/CONFIG.md](docs/CONFIG.md).

## Goals

- **mc muscle memory works.** mc keys win over new features and over configurability.
- **Local, remote and archive panels feel the same.** Same keys, same copy engine.
- **Never lose data.** Overwrites and deletes are confirmed, and a cancelled copy leaves no partial file.
- **Stay responsive.** Copies, archives and remote listings run in the background.
- **Use the tools you already have.** Your ssh config, shell, editor, pager, bat and zoxide, not built-in
  replacements.
- **Useful without a config file.**

## Non-goals

- A complete mc clone. There is no built-in editor or viewer, and no directory hotlist (zoxide covers it).
- mc's persistent subshell. Each command runs in a fresh `$SHELL`; Ctrl-O opens an interactive one.
- Changing files inside archives: browse, extract and pack only.
- Image previews.
- Handling passwords or host keys: ssh asks for those itself.

## Tools

**Required:** Linux, and a terminal with 24-bit color for the default theme.

**Recommended:** each one is optional; without it you only lose the feature next to it.

| Tool | Used for | Without it |
|------|----------|------------|
| OpenSSH client (`ssh`) | SFTP panels, with your `~/.ssh/config`, agent and jump hosts | no SFTP panels |
| [rclone](https://rclone.org) | S3, R2, Google Drive and other [rclone backends](https://rclone.org/overview/) as panels | no rclone panels |
| [bat](https://github.com/sharkdp/bat) | syntax highlighting in quick view (Ctrl-Q) and F3 | plain text |
| [zoxide](https://github.com/ajeetdsouza/zoxide) | `z` jumps; xc also feeds it the dirs you visit | no `z` / `zi` |
| [fzf](https://github.com/junegunn/fzf) | the `zi` picker (zoxide runs it) | `z` still works |
| `xdg-open` (xdg-utils) | Enter opens a file in its desktop app | use F3 / F4 |

**Your environment:** F3 opens `$PAGER` (default: bat if installed, else less), F4 and bulk rename open
`$EDITOR` (default: vi), and commands run in `$SHELL`.
After Ctrl-O the panel follows the shell's directory in bash, zsh and fish.

## Development

`cargo test` and `cargo clippy`. The design and key map are in [PLAN.md](PLAN.md), the reasons behind them in
[docs/DECISIONS.md](docs/DECISIONS.md), and planned features in
[issues](https://github.com/martastain/xc/issues).

Work happens on `develop`. To release, run the *Release* workflow: it fast-forwards `main`, publishes
`v<version>` from `Cargo.toml` with Linux binaries (x86_64, aarch64), and bumps the patch version on `develop`.

## License

[MIT](LICENSE)
