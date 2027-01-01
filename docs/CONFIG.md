# Configuration

`$XDG_CONFIG_HOME/xc/config.toml` (default `~/.config/xc/config.toml`), read once at startup. Without the file you
get the built-in defaults. An unknown section or key, or a bad value, is shown as a notice at startup and the rest
of the file still applies. A syntax error means defaults for everything.

## Colors

```toml
[colors]   # "#rrggbb", a color name ("red", "lightblue") or a 256-color index ("0" to "255")
text = "#cdd6f4"      # also: subtext overlay surface0 surface1 mantle crust
blue = "#89b4fa"      #       lavender teal green yellow peach red
```

The names are the Catppuccin Mocha palette, not what each color is used for. That's enough to switch to another
Catppuccin flavor or fix a contrast.

## User menu (F2)

Your `[[menu]]` entries come after the built-in ones, in file order. Press the entry's key, or select it and press
Enter. The menu is also in F9 → Command → User menu.

```toml
[[menu]]
key = "g"                      # optional, one character
label = "Git log of this file"
cmd = "git log --oneline -- %f | less"
```

Built-in entries: `a` create archive (the Alt-F5 dialog), `d` diff with the same file in the other panel, `u` disk
usage of the selection.

Macros, as in mc. Every value is shell-quoted:

| Macro | Value |
|---|---|
| `%f` | current file |
| `%d` | current directory |
| `%s` | marked files, or the current one |
| `%t` | marked files only |
| `%F` `%D` `%S` `%T` | the same for the other panel |
| `%%` | a literal `%` |

Commands run like ones typed on the command line: in the panel's directory (over ssh on an SFTP panel), then xc waits
for a key. They aren't added to the history and don't run inside archives or on rclone remotes.
Not supported: mc's `%{prompt}`, conditions (`+ t r`) and per-directory `.mc.menu`.
