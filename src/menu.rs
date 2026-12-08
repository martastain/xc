//! F9 pull-down menu (mc layout) and the ssh host list for "SFTP link…".
use ratatui::crossterm::event::{KeyCode, KeyModifiers};

#[derive(Clone, Copy)]
pub enum Cmd {
    Key(KeyCode, KeyModifiers), // same as pressing that key
    Sort,
    Sftp,
    Select(bool),
    Invert,
    CtrlX(char), // mc Ctrl-X prefix commands
}

pub struct Item {
    pub label: &'static str,
    pub key: &'static str,
    pub cmd: Cmd,
}

const fn key(label: &'static str, k: &'static str, code: KeyCode, m: KeyModifiers) -> Item {
    Item { label, key: k, cmd: Cmd::Key(code, m) }
}
const N: KeyModifiers = KeyModifiers::NONE;
const C: KeyModifiers = KeyModifiers::CONTROL;
const A: KeyModifiers = KeyModifiers::ALT;

pub const TITLES: [&str; 5] = ["Left", "File", "Command", "Options", "Right"];

/// Left and Right act on that panel (it becomes active first), like mc.
const PANEL: &[Item] = &[
    Item { label: "SFTP / rclone link…", key: "", cmd: Cmd::Sftp },
    Item { label: "Sort order…", key: "C-F3..F6", cmd: Cmd::Sort },
    key("Quick view", "C-q", KeyCode::Char('q'), C),
    key("Show hidden files", "M-.", KeyCode::Char('.'), A),
    key("Rescan", "C-r", KeyCode::Char('r'), C),
];

const FILE: &[Item] = &[
    key("View", "F3", KeyCode::F(3), N),
    key("Edit", "F4", KeyCode::F(4), N),
    key("Copy", "F5", KeyCode::F(5), N),
    key("Rename/Move", "F6", KeyCode::F(6), N),
    key("Mkdir", "F7", KeyCode::F(7), N),
    key("Delete", "F8", KeyCode::F(8), N),
    Item { label: "Select group", key: "+", cmd: Cmd::Select(true) },
    Item { label: "Unselect group", key: "-", cmd: Cmd::Select(false) },
    Item { label: "Invert selection", key: "*", cmd: Cmd::Invert },
    Item { label: "Chmod", key: "C-x c", cmd: Cmd::CtrlX('c') },
    Item { label: "Chown", key: "C-x o", cmd: Cmd::CtrlX('o') },
    Item { label: "Hard link", key: "C-x l", cmd: Cmd::CtrlX('l') },
    Item { label: "Symlink", key: "C-x s", cmd: Cmd::CtrlX('s') },
    Item { label: "Relative symlink", key: "C-x v", cmd: Cmd::CtrlX('v') },
    Item { label: "Bulk rename", key: "C-x r", cmd: Cmd::CtrlX('r') },
    key("Pack", "M-F5", KeyCode::F(5), A),
    key("Quit", "F10", KeyCode::F(10), N),
];

const COMMAND: &[Item] = &[
    key("User menu", "F2", KeyCode::F(2), N),
    key("Background jobs", "M-j", KeyCode::Char('j'), A),
    key("Subshell", "C-o", KeyCode::Char('o'), C),
    key("Swap panels", "C-u", KeyCode::Char('u'), C),
    key("Help", "F1", KeyCode::F(1), N),
];

const OPTIONS: &[Item] = &[key("Key bar", "M-k", KeyCode::Char('k'), A), key("Show hidden files", "M-.", KeyCode::Char('.'), A)];

pub fn items(top: usize) -> &'static [Item] {
    match top {
        1 => FILE,
        2 => COMMAND,
        3 => OPTIONS,
        _ => PANEL,
    }
}

/// Concrete `Host` names from ~/.ssh/config (patterns with * ? ! are skipped).
/// shortcut: doesn't follow `Include`; add it if hosts live in included files.
pub fn ssh_hosts() -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    parse_hosts(&std::fs::read_to_string(format!("{home}/.ssh/config")).unwrap_or_default())
}

fn parse_hosts(cfg: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in cfg.lines() {
        let line = line.trim();
        let Some((kw, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else { continue };
        if !kw.eq_ignore_ascii_case("host") {
            continue;
        }
        for h in rest.split_whitespace().map(|h| h.trim_start_matches('=')) {
            if !h.is_empty() && !h.contains(['*', '?', '!']) && !out.iter().any(|o| o == h) {
                out.push(h.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macros() {
        let q = |s: &str| if s.contains(' ') { format!("'{s}'") } else { s.to_string() };
        let side = |dir: &str, file: &str, tagged: &[&str]| Side { dir: dir.into(), file: file.into(), tagged: tagged.iter().map(|s| s.to_string()).collect() };
        let (a, b) = (side("/a", "x y", &[]), side("/b", "z", &["p", "q r"]));
        assert_eq!(expand("du %s; cp %f %D/%F", &a, &b, q), "du 'x y'; cp 'x y' /b/z");
        assert_eq!(expand("%S|%T|%t|100%%|%q|%", &a, &b, q), "p 'q r'|p 'q r'||100%|%q|%");
    }

    #[test]
    fn host_list() {
        let cfg = "Host *\n  ForwardAgent no\nHost blue blue.ext\n\tHostName 10.0.0.1\nhost=moody\nHost nbla.xyz *.nbla.xyz\nHostName x\nMatch host foo\nHost blue\n";
        assert_eq!(parse_hosts(cfg), vec!["blue", "blue.ext", "moody", "nbla.xyz"]);
    }
}

/// One panel as the user-menu macros see it (names relative to `dir`).
pub struct Side {
    pub dir: String,
    pub file: String,         // under the cursor ("" on "..")
    pub tagged: Vec<String>,
}

/// mc-style user-menu macros: %f current file, %d dir, %s tagged or current, %t tagged, %% = %.
/// Uppercase = the other panel. Every substituted value is shell-quoted.
pub fn expand(cmd: &str, cur: &Side, other: &Side, quote: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut it = cmd.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(m) = it.next() else {
            out.push('%');
            break;
        };
        let side = if m.is_ascii_uppercase() { other } else { cur };
        let list = |v: &[String]| v.iter().map(|n| quote(n)).collect::<Vec<_>>().join(" ");
        match m.to_ascii_lowercase() {
            '%' => out.push('%'),
            'f' => out += &quote(&side.file),
            'd' => out += &quote(&side.dir),
            't' => out += &list(&side.tagged),
            's' if side.tagged.is_empty() => out += &quote(&side.file),
            's' => out += &list(&side.tagged),
            _ => {
                out.push('%');
                out.push(m);
            }
        }
    }
    out
}
