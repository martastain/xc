//! Multi-field dialogs (chmod, chown, links): text fields, checkboxes and buttons with focus.
//! Drawing lives in ui/dialog.rs (`draw_form`); what a form *does* on submit lives in app/actions.rs.
use crate::input::TextInput;
use crate::vfs::Endpoint;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use std::path::PathBuf;

pub enum Item {
    Note(String), // plain text line, not focusable
    Text { label: String, input: TextInput },
    Check { label: &'static str, on: bool, row: u8 }, // checks with the same row draw side by side
    Button { label: &'static str, ok: bool },
}

#[derive(Clone, Copy, PartialEq)]
pub enum LinkKind {
    Hard,
    Sym,
    RelSym,
}

pub enum Kind {
    Chmod { ep: Endpoint, targets: Vec<PathBuf> },
    Chown { targets: Vec<PathBuf> },
    Link { ep: Endpoint, kind: LinkKind, dir: PathBuf }, // dir: where relative link names are resolved
}

pub struct Form {
    pub title: String,
    pub items: Vec<Item>,
    pub focus: usize,
    pub kind: Kind,
}

pub enum Outcome {
    Stay,
    Cancel,
    Submit,
}

/// chmod checkbox order → permission bit.
pub const BITS: [u32; 12] = [0o4000, 0o2000, 0o1000, 0o400, 0o200, 0o100, 0o40, 0o20, 0o10, 0o4, 0o2, 0o1];
const BIT_LABELS: [&str; 12] =
    ["set uid", "set gid", "sticky", "owner read", "write", "exec", "group read", "write", "exec", "other read", "write", "exec"];

fn buttons(ok: &'static str) -> [Item; 2] {
    [Item::Button { label: ok, ok: true }, Item::Button { label: "Cancel", ok: false }]
}

impl Form {
    pub fn chmod(ep: Endpoint, targets: Vec<PathBuf>, mode: u32) -> Form {
        let what = match targets.as_slice() {
            [one] => format!("{}", one.display()),
            many => format!("{} files", many.len()),
        };
        let mut items = vec![Item::Note(what), Item::Text { label: "Octal".into(), input: TextInput::new(format!("{:04o}", mode & 0o7777)) }];
        items.extend(BITS.iter().zip(BIT_LABELS).enumerate().map(|(i, (b, label))| Item::Check { label, on: mode & b != 0, row: (i / 3) as u8 }));
        items.extend(buttons("Set"));
        Form { title: " Chmod ".into(), items, focus: 1, kind: Kind::Chmod { ep, targets } }
    }

    pub fn chown(targets: Vec<PathBuf>, user: String, group: String) -> Form {
        let what = match targets.as_slice() {
            [one] => format!("{}", one.display()),
            many => format!("{} files", many.len()),
        };
        let mut items = vec![
            Item::Note(what),
            Item::Text { label: "User (name or id)".into(), input: TextInput::new(user) },
            Item::Text { label: "Group (name or id)".into(), input: TextInput::new(group) },
            Item::Check { label: "Recursive", on: false, row: 0 },
        ];
        items.extend(buttons("Set"));
        Form { title: " Chown ".into(), items, focus: 1, kind: Kind::Chown { targets } }
    }

    pub fn link(ep: Endpoint, kind: LinkKind, dir: PathBuf, target: String, name: String) -> Form {
        let (title, tlabel) = match kind {
            LinkKind::Hard => (" Hard link ", "Existing file"),
            LinkKind::Sym => (" Symbolic link ", "Points to (absolute)"),
            LinkKind::RelSym => (" Relative symlink ", "Points to (made relative to the link)"),
        };
        let mut items = vec![
            Item::Text { label: tlabel.into(), input: TextInput::new(target) },
            Item::Text { label: "Link name".into(), input: TextInput::new(name) },
        ];
        items.extend(buttons("Create"));
        Form { title: title.into(), items, focus: 1, kind: Kind::Link { ep, kind, dir } }
    }

    pub fn text(&self, i: usize) -> &str {
        match &self.items[i] {
            Item::Text { input, .. } => &input.text,
            _ => "",
        }
    }

    /// Text of the n-th text field.
    pub fn field(&self, n: usize) -> &str {
        let i = self.items.iter().enumerate().filter(|(_, it)| matches!(it, Item::Text { .. })).nth(n).map_or(0, |(i, _)| i);
        self.text(i)
    }

    /// State of the first checkbox labelled `label`.
    pub fn checked(&self, label: &str) -> bool {
        self.items.iter().any(|it| matches!(it, Item::Check { label: l, on: true, .. } if *l == label))
    }

    /// Checked bits of a chmod form.
    pub fn mode(&self) -> Option<u32> {
        u32::from_str_radix(self.field(0).trim(), 8).ok().filter(|m| *m <= 0o7777)
    }

    fn step(&mut self, d: isize) {
        let n = self.items.len() as isize;
        let mut i = self.focus as isize;
        for _ in 0..n {
            i = (i + d).rem_euclid(n);
            if !matches!(self.items[i as usize], Item::Note(_)) {
                break;
            }
        }
        self.focus = i as usize;
    }

    pub fn key(&mut self, k: &KeyEvent) -> Outcome {
        let f = self.focus;
        match (k.code, &mut self.items[f]) {
            (KeyCode::Esc, _) => return Outcome::Cancel,
            (KeyCode::Tab | KeyCode::Down, _) => self.step(1),
            (KeyCode::BackTab | KeyCode::Up, _) => self.step(-1),
            (KeyCode::Enter, Item::Button { ok: false, .. }) => return Outcome::Cancel,
            (KeyCode::Enter, _) => return Outcome::Submit,
            (KeyCode::Char(' '), Item::Check { on, .. }) => {
                *on = !*on;
                self.sync(f);
            }
            // checks sit in rows: Left/Right walk along them
            (KeyCode::Left, Item::Check { .. } | Item::Button { .. }) => self.step(-1),
            (KeyCode::Right, Item::Check { .. } | Item::Button { .. }) => self.step(1),
            (_, Item::Text { input, .. }) => {
                if input.edit(k, true) {
                    self.sync(f);
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    /// Mouse click on item `i`; `col` = char column inside a text field.
    pub fn click(&mut self, i: usize, col: usize) -> Outcome {
        if matches!(self.items.get(i), None | Some(Item::Note(_))) {
            return Outcome::Stay;
        }
        self.focus = i;
        match &mut self.items[i] {
            Item::Check { on, .. } => {
                *on = !*on;
                self.sync(i);
            }
            Item::Button { ok, .. } => return if *ok { Outcome::Submit } else { Outcome::Cancel },
            Item::Text { input, .. } => input.cur = input.text.char_indices().nth(col).map_or(input.text.len(), |(b, _)| b),
            Item::Note(_) => {}
        }
        Outcome::Stay
    }

    /// chmod: keep the octal field and the checkboxes in step, whichever was edited.
    fn sync(&mut self, changed: usize) {
        if !matches!(self.kind, Kind::Chmod { .. }) {
            return;
        }
        let checks = || 2..2 + BITS.len(); // Note, Octal, then the 12 checks
        if changed == 1 {
            if let Some(m) = self.mode() {
                for (i, b) in checks().zip(BITS) {
                    if let Item::Check { on, .. } = &mut self.items[i] {
                        *on = m & b != 0;
                    }
                }
            }
        } else {
            let m = checks().zip(BITS).filter(|(i, _)| matches!(self.items[*i], Item::Check { on: true, .. })).fold(0, |m, (_, b)| m | b);
            if let Item::Text { input, .. } = &mut self.items[1] {
                input.set(format!("{m:04o}"));
            }
        }
    }
}

/// `target` written relative to `dir` (both absolute, already normalized).
pub fn relative(target: &std::path::Path, dir: &std::path::Path) -> PathBuf {
    let (t, d): (Vec<_>, Vec<_>) = (target.components().collect(), dir.components().collect());
    let common = t.iter().zip(&d).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..d.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c);
    }
    if out.as_os_str().is_empty() { PathBuf::from(".") } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyModifiers;
    use std::path::Path;

    #[test]
    fn chmod_sync() {
        let mut f = Form::chmod(Endpoint::Local, vec!["/x".into()], 0o100644);
        assert_eq!(f.mode(), Some(0o644));
        let key = |f: &mut Form, c| drop(f.key(&KeyEvent::new(c, KeyModifiers::NONE)));
        // owner exec is check #6 (index 2 + 5)
        f.focus = 7;
        key(&mut f, KeyCode::Char(' '));
        assert_eq!(f.field(0), "0744");
        // typing in the octal field updates the checks
        f.focus = 1;
        key(&mut f, KeyCode::Backspace);
        key(&mut f, KeyCode::Char('0'));
        assert_eq!(f.mode(), Some(0o740));
        assert!(matches!(f.items[2 + 9], Item::Check { on: false, .. }));
        assert!(matches!(f.items[2 + 6], Item::Check { on: true, .. }));
        f.focus = 0;
        f.step(-1); // wraps past the Note
        assert!(matches!(f.items[f.focus], Item::Button { ok: false, .. }));
    }

    #[test]
    fn relative_paths() {
        assert_eq!(relative(Path::new("/a/b/f"), Path::new("/a/c")), PathBuf::from("../b/f"));
        assert_eq!(relative(Path::new("/a/b/f"), Path::new("/a/b")), PathBuf::from("f"));
        assert_eq!(relative(Path::new("/x"), Path::new("/a/b")), PathBuf::from("../../x"));
    }
}
