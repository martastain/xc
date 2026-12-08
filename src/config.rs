//! `$XDG_CONFIG_HOME/xc/config.toml`, read once at startup. Missing file = defaults.

use ratatui::style::Color;
use std::path::PathBuf;
use std::sync::OnceLock;

/// The palette the UI draws with (Catppuccin Mocha names); `[colors]` overrides single entries.
pub struct Palette {
    pub text: Color,
    pub subtext: Color,
    pub overlay: Color,
    pub surface0: Color,
    pub surface1: Color,
    pub mantle: Color,
    pub crust: Color,
    pub blue: Color,
    pub lavender: Color,
    pub teal: Color,
    pub green: Color,
    pub yellow: Color,
    pub peach: Color,
    pub red: Color,
}

impl Default for Palette {
    fn default() -> Self {
        let c = |r, g, b| Color::Rgb(r, g, b);
        Palette {
            text: c(0xcd, 0xd6, 0xf4),
            subtext: c(0xa6, 0xad, 0xc8),
            overlay: c(0x6c, 0x70, 0x86),
            surface0: c(0x31, 0x32, 0x44),
            surface1: c(0x45, 0x47, 0x5a),
            mantle: c(0x18, 0x18, 0x25),
            crust: c(0x11, 0x11, 0x1b),
            blue: c(0x89, 0xb4, 0xfa),
            lavender: c(0xb4, 0xbe, 0xfe),
            teal: c(0x94, 0xe2, 0xd5),
            green: c(0xa6, 0xe3, 0xa1),
            yellow: c(0xf9, 0xe2, 0xaf),
            peach: c(0xfa, 0xb3, 0x87),
            red: c(0xf3, 0x8b, 0xa8),
        }
    }
}

/// F2 user menu entry.
pub struct UserItem {
    pub key: Option<char>,
    pub label: String,
    pub run: Run,
}

pub enum Run {
    Pack,          // the built-in pack dialog (Alt-F5)
    Shell(String), // command line with mc-style %-macros, see menu::expand
}

#[derive(Default)]
pub struct Config {
    pub palette: Palette,
    pub menu: Vec<UserItem>, // built-ins first, then [[menu]] from the file
}

static CONFIG: OnceLock<Config> = OnceLock::new();

pub fn get() -> &'static Config {
    CONFIG.get_or_init(|| Config { palette: Palette::default(), menu: builtin_menu() })
}

pub fn pal() -> &'static Palette {
    &get().palette
}

fn builtin_menu() -> Vec<UserItem> {
    let sh = |key, label: &str, cmd: &str| UserItem { key: Some(key), label: label.into(), run: Run::Shell(cmd.into()) };
    vec![
        UserItem { key: Some('a'), label: "Create archive from selection".into(), run: Run::Pack },
        sh('d', "Diff with the same file in the other panel", "diff -u %f %D/%f | ${PAGER:-less}"),
        sh('u', "Disk usage of selection", "du -sh %s"),
    ]
}

pub fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"));
    base.join("xc/config.toml")
}

/// Read the config file and install it; returns problems to show the user (the rest still applies).
pub fn load() -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path()) else { return Vec::new() };
    let (config, errs) = parse(&text);
    let _ = CONFIG.set(config);
    errs
}

fn parse(text: &str) -> (Config, Vec<String>) {
    let mut c = Config { palette: Palette::default(), menu: builtin_menu() };
    let mut errs = Vec::new();
    let table: toml::Table = match text.parse() {
        Ok(t) => t,
        Err(e) => return (c, vec![format!("config.toml: {e}")]),
    };
    let p = &mut c.palette;
    for (section, v) in &table {
        match (section.as_str(), v) {
            ("menu", toml::Value::Array(items)) => {
                for (i, it) in items.iter().enumerate() {
                    match user_item(it) {
                        Ok(item) => c.menu.push(item),
                        Err(e) => errs.push(format!("config.toml: menu #{}: {e}", i + 1)),
                    }
                }
            }
            ("colors", toml::Value::Table(colors)) => {
                for (name, v) in colors {
                    let slot = match name.as_str() {
                        "text" => &mut p.text,
                        "subtext" => &mut p.subtext,
                        "overlay" => &mut p.overlay,
                        "surface0" => &mut p.surface0,
                        "surface1" => &mut p.surface1,
                        "mantle" => &mut p.mantle,
                        "crust" => &mut p.crust,
                        "blue" => &mut p.blue,
                        "lavender" => &mut p.lavender,
                        "teal" => &mut p.teal,
                        "green" => &mut p.green,
                        "yellow" => &mut p.yellow,
                        "peach" => &mut p.peach,
                        "red" => &mut p.red,
                        _ => {
                            errs.push(format!("config.toml: unknown color '{name}'"));
                            continue;
                        }
                    };
                    // ratatui parses "#rrggbb", names ("red", "lightblue") and 0-255 indexes
                    match v.as_str().map(str::parse::<Color>) {
                        Some(Ok(c)) => *slot = c,
                        _ => errs.push(format!("config.toml: colors.{name}: expected \"#rrggbb\" or a color name")),
                    }
                }
            }
            _ => errs.push(format!("config.toml: unknown section '{section}'")),
        }
    }
    (c, errs)
}

/// `[[menu]]` table: label + cmd required, key optional (one character).
fn user_item(v: &toml::Value) -> Result<UserItem, String> {
    let t = v.as_table().ok_or("expected a table")?;
    if let Some(k) = t.keys().find(|k| !["key", "label", "cmd"].contains(&k.as_str())) {
        return Err(format!("unknown field '{k}'"));
    }
    let s = |f: &str| t.get(f).map(|v| v.as_str().map(str::to_string).ok_or(format!("{f}: expected a string"))).transpose();
    let key = match s("key")? {
        None => None,
        Some(k) if k.chars().count() == 1 => k.chars().next(),
        Some(k) => return Err(format!("key: one character, got '{k}'")),
    };
    let label = s("label")?.ok_or("label missing")?;
    let cmd = s("cmd")?.ok_or("cmd missing")?;
    Ok(UserItem { key, label, run: Run::Shell(cmd) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        let (c, errs) = parse("[colors]\nblue = \"#010203\"\nred = \"green\"\nbogus = \"#000000\"\ntext = 5\n[nope]\n");
        let p = c.palette;
        assert_eq!(p.blue, Color::Rgb(1, 2, 3));
        assert_eq!(p.red, Color::Green);
        assert_eq!(p.text, Palette::default().text);
        assert_eq!(errs.len(), 3, "{errs:?}");
        assert_eq!(parse("[colors").1.len(), 1);
    }

    #[test]
    fn menu() {
        let n = builtin_menu().len();
        let (c, errs) = parse("[[menu]]\nkey = \"g\"\nlabel = \"Git log\"\ncmd = \"git log %f\"\n[[menu]]\nlabel = \"no cmd\"\n[[menu]]\nkey = \"gg\"\nlabel = \"x\"\ncmd = \"y\"\n");
        assert_eq!(c.menu.len(), n + 1);
        assert!(matches!(&c.menu[n], UserItem { key: Some('g'), run: Run::Shell(s), .. } if s == "git log %f"));
        assert_eq!(errs.len(), 2, "{errs:?}");
    }
}
