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
    #[test]
    fn host_list() {
        let cfg = "Host *\n  ForwardAgent no\nHost blue blue.ext\n\tHostName 10.0.0.1\nhost=moody\nHost nbla.xyz *.nbla.xyz\nHostName x\nMatch host foo\nHost blue\n";
        assert_eq!(super::parse_hosts(cfg), vec!["blue", "blue.ext", "moody", "nbla.xyz"]);
    }
}
