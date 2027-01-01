# xc

Two-panel TUI file manager for Linux: Midnight Commander keys, plus SFTP and rclone remotes, archive browsing,
zoxide jumps (`z`/`zi`) and bulk rename in `$EDITOR`.

**Install:** 

```bash
curl -fsSL https://raw.githubusercontent.com/martastain/xc/main/install.sh | sh
```

(latest release into `~/.local/bin`; rerun to update), grab the binary from
[Releases](https://github.com/martastain/xc/releases), or `cargo install --git https://github.com/martastain/xc`.

**Use:** run `xc`. F1 lists the keys, F9 opens the menu. Optional config: `~/.config/xc/config.toml`
(colors, F2 user menu; see [docs/M5.md](docs/M5.md)).

**Release:** work happens on `develop`. Run the *Release* workflow to fast-forward `main`, publish
`v<version>` from `Cargo.toml` with Linux binaries (x86_64, aarch64), and bump the patch version on `develop`.
