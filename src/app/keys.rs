//! Keyboard: what each key does in every mode, the F9 menu and the Ctrl-X prefix. HELP (F1) lists the keys.
use super::actions::what;
use super::fetch::{upload_title, viewer};
use super::nav::quote;
use super::{Act, App, Mode};
use crate::form::LinkKind;
use crate::input::TextInput;
use crate::panel::{Loc, SortKey};
use crate::state::recent_hosts;
use crate::vfs::Endpoint;
use crate::{archive, config, form, menu, ops, sftp, shell, ui};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::DefaultTerminal;
use std::time::{Duration, Instant};

const HELP: &str = "\
F1 help      F3 view     F4 edit     F5 copy     F6 move/rename (Shift: in place)
F7 mkdir     F8 delete   F9 menu     F10 quit    Esc+digit = F-key
Tab other panel   Enter open/run/xdg-open   Ctrl-PgUp parent dir
Mouse: double-click = Enter, right-drag = mark, header = sort, Shift+drag = copy text
Ins / Ctrl-T / Shift-Up/Down select   + select glob   - unselect glob   * invert
Ctrl-S / Alt-S quick search (again = next)
Ctrl-F3 name  Ctrl-F4 ext  Ctrl-F5 time  Ctrl-F6 size (again = reverse)
Ctrl-O shell (panel follows its cwd)   Ctrl-R reload   Ctrl-U swap panels
Alt-I other panel = this dir   Ctrl-Space dir size
Alt-Enter put name   Alt-A put path   Alt-Shift-A other path
Alt-P / Alt-N command history   Ctrl-W delete word   Alt-. hidden files
Alt-K toggle key bar           Esc+key = Alt+key
Ctrl-Q quick view (Tab = scroll it)   Alt-F5 pack   Alt-J jobs   Enter on zip/tar = browse
F2 user menu (built-ins + [[menu]] in ~/.config/xc/config.toml; %f %d %s %t, uppercase = other panel)
Ctrl-X c chmod  o chown  l hard link  s symlink  v relative symlink  r bulk rename in $EDITOR
cd host:path / cd sftp://user@host:port/path = remote panel (bare cd = back home)
cd remote:path for rclone remotes (S3, R2, Drive, …)
z words = zoxide jump   zi = pick with fzf";

impl App {
    pub(super) fn key(&mut self, k: KeyEvent, term: &mut DefaultTerminal) {
        self.waiting = None;
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Normal => self.key_normal(k, term),
            Mode::Message(_) => {}
            Mode::Form(mut fm) => match fm.key(&k) {
                form::Outcome::Stay => self.mode = Mode::Form(fm),
                form::Outcome::Cancel => {}
                form::Outcome::Submit => self.submit_form(fm),
            },
            Mode::Confirm { msg, act, yes } => match k.code {
                KeyCode::Char('y' | 'Y') => self.exec(act, String::new(), term),
                KeyCode::Enter if yes => self.exec(act, String::new(), term),
                KeyCode::Char('n' | 'N') | KeyCode::Esc | KeyCode::Enter => {}
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => self.mode = Mode::Confirm { msg, act, yes: !yes },
                _ => self.mode = Mode::Confirm { msg, act, yes },
            },
            Mode::Input { title, mut text, act } => {
                match k.code {
                    KeyCode::Enter => return self.exec(act, text.text, term),
                    KeyCode::Esc => return,
                    _ => drop(text.edit(&k, true)),
                }
                self.mode = Mode::Input { title, text, act };
            }
            Mode::Jobs { mut sel } => {
                match k.code {
                    KeyCode::Up => sel = sel.saturating_sub(1),
                    KeyCode::Down => sel += 1,
                    KeyCode::Delete | KeyCode::F(8) | KeyCode::Char('c') => {
                        if let Some(j) = self.jobs.list.get(sel) {
                            j.p.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    KeyCode::Esc | KeyCode::Enter => return,
                    _ => {}
                }
                if !self.jobs.list.is_empty() {
                    self.mode = Mode::Jobs { sel: sel.min(self.jobs.list.len() - 1) };
                }
            }
            Mode::Menu { mut top, mut sel } => {
                let n = menu::items(top).len();
                match k.code {
                    KeyCode::Left => (top, sel) = ((top + menu::TITLES.len() - 1) % menu::TITLES.len(), 0),
                    KeyCode::Right | KeyCode::Tab => (top, sel) = ((top + 1) % menu::TITLES.len(), 0),
                    KeyCode::Up => sel = (sel + n - 1) % n,
                    KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::Enter => return self.run_menu(top, sel, term),
                    KeyCode::Esc | KeyCode::F(9) | KeyCode::F(10) => return,
                    _ => {}
                }
                self.mode = Mode::Menu { top, sel };
            }
            Mode::Hosts { mut sel, hosts } => {
                let n = hosts.len();
                match k.code {
                    KeyCode::Up => sel = (sel + n - 1) % n,
                    KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::PageUp | KeyCode::Home => sel = 0,
                    KeyCode::PageDown | KeyCode::End => sel = n - 1,
                    KeyCode::Esc => return,
                    KeyCode::Enter if sel == 0 => {
                        return self.mode = Mode::Input {
                            title: " SFTP link: host, host:path or sftp://user@host:port/path ".into(),
                            text: TextInput::default(),
                            act: Act::Connect,
                        };
                    }
                    KeyCode::Enter => return self.connect_to(term, &hosts[sel]),
                    // type a letter to jump to the next host starting with it
                    KeyCode::Char(c) => {
                        if let Some(i) = (1..n).map(|i| (sel + i) % n).find(|&i| i > 0 && hosts[i].to_lowercase().starts_with(c.to_ascii_lowercase())) {
                            sel = i;
                        }
                    }
                    _ => {}
                }
                self.mode = Mode::Hosts { sel, hosts };
            }
            Mode::UserMenu { mut sel } => {
                let items = &config::get().menu;
                let n = items.len();
                match k.code {
                    KeyCode::Up => sel = (sel + n - 1) % n,
                    KeyCode::Down => sel = (sel + 1) % n,
                    KeyCode::PageUp | KeyCode::Home => sel = 0,
                    KeyCode::PageDown | KeyCode::End => sel = n - 1,
                    KeyCode::Esc | KeyCode::F(2) | KeyCode::F(10) => return,
                    KeyCode::Enter => return self.run_user_item(sel, term),
                    KeyCode::Char(c) => {
                        if let Some(i) = items.iter().position(|it| it.key == Some(c)) {
                            return self.run_user_item(i, term);
                        }
                    }
                    _ => {}
                }
                self.mode = Mode::UserMenu { sel };
            }
            Mode::Sort { mut sel } => {
                let pick = match k.code {
                    KeyCode::Up => {
                        sel = sel.saturating_sub(1);
                        None
                    }
                    KeyCode::Down => {
                        sel = (sel + 1).min(ui::SORTS.len() - 1);
                        None
                    }
                    KeyCode::Enter => Some(ui::SORTS[sel].0),
                    KeyCode::Char('n') => Some(SortKey::Name),
                    KeyCode::Char('e') => Some(SortKey::Ext),
                    KeyCode::Char('t') => Some(SortKey::Mtime),
                    KeyCode::Char('s') => Some(SortKey::Size),
                    KeyCode::Esc => return,
                    _ => None,
                };
                match pick {
                    Some(key) => self.panel().set_sort(key),
                    None => self.mode = Mode::Sort { sel },
                }
            }
        }
    }

    pub(super) fn key_normal(&mut self, k: KeyEvent, term: &mut DefaultTerminal) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);

        // mc: Esc then a key = Alt+key (so Esc 5 = Alt-5 = F5, Esc . = Alt-.). Expires so a stray
        // Esc doesn't hijack later typing; Esc Esc just cancels.
        if let Some(t) = self.esc.take()
            && t.elapsed() < Duration::from_millis(1500)
            && !alt
        {
            if k.code == KeyCode::Esc {
                return;
            }
            return self.key_normal(KeyEvent::new(k.code, k.modifiers | KeyModifiers::ALT), term);
        }
        if std::mem::take(&mut self.ctrl_x) {
            if let KeyCode::Char(c) = k.code {
                self.ctrl_x_cmd(c.to_ascii_lowercase(), term);
            }
            return;
        }
        if k.code == KeyCode::Char('x') && ctrl {
            self.ctrl_x = true;
            return;
        }
        if k.code == KeyCode::Esc {
            // an Esc that cancels quick search is just a cancel, not an Alt prefix
            if self.panel().search.take().is_none() {
                self.esc = Some(Instant::now());
            }
            return;
        }

        if let Some(mut s) = self.panel().search.take() {
            let p = self.panel();
            match k.code {
                KeyCode::Char('s') if ctrl || alt => {
                    p.search_from(&s, p.cursor + 1);
                }
                KeyCode::Char(c) if !ctrl && !alt => {
                    s.push(c);
                    if !p.search_from(&s, p.cursor) {
                        s.pop(); // like mc: refuse a char that matches nothing
                    }
                }
                KeyCode::Backspace => drop(s.pop()),
                _ => return self.key_normal(k, term), // any other key leaves search and acts normally
            }
            p.search = Some(s);
            return;
        }

        if self.quick_view && self.qv_focus {
            let h = self.qv_area.height.saturating_sub(2) as usize;
            let less = !ctrl && !alt && self.cmd.text.is_empty(); // Space/b page like less, unless typing a command
            let s = &mut self.qv_scroll; // the drawing clamps it to the end
            match k.code {
                KeyCode::Up => *s = s.saturating_sub(1),
                KeyCode::Down => *s += 1,
                KeyCode::PageUp => *s = s.saturating_sub(h.saturating_sub(1)),
                KeyCode::Char('b') if less => *s = s.saturating_sub(h.saturating_sub(1)),
                KeyCode::PageDown => *s += h.saturating_sub(1),
                KeyCode::Char(' ') if less => *s += h.saturating_sub(1),
                KeyCode::Home => *s = 0,
                KeyCode::End => *s = usize::MAX,
                KeyCode::Tab => self.qv_focus = false,
                _ => return self.key_on_panel(k, term),
            }
            return;
        }
        self.key_on_panel(k, term)
    }

    fn key_on_panel(&mut self, k: KeyEvent, term: &mut DefaultTerminal) {
        let (ctrl, alt) = (k.modifiers.contains(KeyModifiers::CONTROL), k.modifiers.contains(KeyModifiers::ALT));
        let h = self.panel().height as isize;
        match k.code {
            KeyCode::F(5) if alt => self.start_pack(),
            KeyCode::F(n @ 3..=6) if ctrl => {
                let key = [SortKey::Name, SortKey::Ext, SortKey::Mtime, SortKey::Size][n as usize - 3];
                self.panel().set_sort(key);
            }
            // Shift-F5/F6 (some terminals send F15/F16): copy/rename within this dir (mc)
            KeyCode::F(n @ (5 | 6 | 15 | 16)) if n > 6 || k.modifiers.contains(KeyModifiers::SHIFT) => self.shift_transfer(n % 10 == 6),
            KeyCode::F(n) if !ctrl && !alt => self.fkey(n, term),
            KeyCode::Char(c @ '0'..='9') if alt => self.fkey(fnum(c), term),
            KeyCode::Tab if self.quick_view => self.qv_focus = true,
            KeyCode::Tab => self.active ^= 1,
            KeyCode::Up if k.modifiers.contains(KeyModifiers::SHIFT) => self.panel().toggle_tag(-1),
            KeyCode::Down if k.modifiers.contains(KeyModifiers::SHIFT) => self.panel().toggle_tag(1),
            KeyCode::Up => self.panel().move_by(-1),
            KeyCode::Down => self.panel().move_by(1),
            KeyCode::PageUp if ctrl => {
                let t = self.panel().parent_target();
                self.go_active(t);
            }
            KeyCode::PageUp => self.panel().move_by(1 - h),
            KeyCode::PageDown => self.panel().move_by(h - 1),
            KeyCode::Home => self.panel().cursor = 0,
            KeyCode::End => self.panel().move_by(isize::MAX / 2),
            KeyCode::Enter if alt || ctrl => {
                if let Some(e) = self.panels[self.active].current().filter(|e| !e.is_up()) {
                    let s = format!("{} ", quote(&e.name));
                    self.cmd.insert(&s);
                }
            }
            KeyCode::Enter if !self.cmd.text.trim().is_empty() => self.run_command(term),
            KeyCode::Enter => self.open(term),
            KeyCode::Insert => self.panel().toggle_tag(1),
            KeyCode::Char('t') if ctrl => self.panel().toggle_tag(1),
            KeyCode::Char(' ') if ctrl => self.measure_dirs(),
            KeyCode::Char('s') if ctrl || alt => self.panel().search = Some(String::new()),
            KeyCode::Char('r') if ctrl => self.reload_all(),
            KeyCode::Char('u') if ctrl => self.panels.swap(0, 1),
            KeyCode::Char('o') if ctrl => {
                if let Loc::Sftp(h, _) = self.panel().loc.clone()
                    && h.rclone
                {
                    self.mode = Mode::Message("no shell on an rclone remote".into());
                } else if let Loc::Sftp(h, dir) = self.panel().loc.clone() {
                    let mut c = h.remote_cmd(&dir, None);
                    shell::suspend(term, || drop(c.status()));
                } else {
                    let dir = self.panel().loc.shell_dir();
                    if let Some(d) = shell::suspend(term, || shell::subshell(&dir))
                        && d != dir
                    {
                        self.go(self.active, Loc::Local(d), None);
                    }
                }
                self.reload_all();
            }
            KeyCode::Char('i') if alt => {
                let p = &self.panels[self.active];
                let sel = p.current().map(|e| e.os.clone());
                self.go(self.active ^ 1, p.loc.clone(), sel);
            }
            KeyCode::Char('k') if alt => self.show_keybar = !self.show_keybar,
            KeyCode::Char('q') if ctrl => (self.quick_view, self.qv_focus) = (!self.quick_view, false),
            KeyCode::Char('j') if alt => match self.jobs.list.len() {
                0 => self.mode = Mode::Message("no background jobs".into()),
                _ => self.mode = Mode::Jobs { sel: 0 },
            },
            KeyCode::Char('.') if alt => {
                // global like mc's option, so one stored value covers both panels
                let on = !self.panel().show_hidden;
                for p in &mut self.panels {
                    p.show_hidden = on;
                    p.reload();
                }
            }
            KeyCode::Char(c @ ('a' | 'A')) if alt => {
                let i = if c == 'A' || k.modifiers.contains(KeyModifiers::SHIFT) { self.active ^ 1 } else { self.active };
                let s = format!("{} ", quote(&self.panels[i].loc.address()));
                self.cmd.insert(&s);
            }
            KeyCode::Char('p') if alt && self.hist > 0 => {
                self.hist -= 1;
                self.cmd.set(self.history[self.hist].clone());
            }
            KeyCode::Char('n') if alt => {
                self.hist = (self.hist + 1).min(self.history.len());
                self.cmd.set(self.history.get(self.hist).cloned().unwrap_or_default());
            }
            KeyCode::Char(c) if !ctrl && !alt => match c {
                '+' if self.cmd.text.is_empty() => {
                    self.mode = Mode::Input { title: " Select ".into(), text: TextInput::new("*"), act: Act::Tag(true) }
                }
                '-' if self.cmd.text.is_empty() => {
                    self.mode = Mode::Input { title: " Unselect ".into(), text: TextInput::new("*"), act: Act::Tag(false) }
                }
                '*' if self.cmd.text.is_empty() => self.panel().invert_tags(),
                _ => self.cmd.insert(c.encode_utf8(&mut [0; 4])),
            },
            _ => drop(self.cmd.edit(&k, false)),
        }
    }

    fn fkey(&mut self, n: u8, term: &mut DefaultTerminal) {
        let other = self.panels[self.active ^ 1].loc.address();
        let other_arc = self.panels[self.active ^ 1].loc.is_archive();
        let in_arc = self.panel().loc.is_archive();
        let targets = self.panel().targets();
        let what = what(&targets);
        match n {
            1 => self.mode = Mode::Message(HELP.into()),
            2 => self.mode = Mode::UserMenu { sel: 0 },
            3 | 4 => {
                let p = &self.panels[self.active];
                let Some(e) = p.current() else { return };
                if e.is_dir {
                    return self.open(term);
                }
                let verb = if n == 3 { "View" } else { "Edit" };
                let (file, dir) = (p.loc.child(&e.os), p.loc.shell_dir());
                match &p.loc {
                    Loc::Local(_) => {
                        let (var, fb) = viewer(n == 4);
                        shell::suspend(term, || shell::open_with(var, fb, &file, &dir));
                        self.reload_all();
                    }
                    Loc::Sftp(h, _) => {
                        let ep = Endpoint::Sftp(h.clone());
                        // F4 twice in a row: the first edit may still be on its way up
                        if self.jobs.list.iter().any(|j| j.title == upload_title(&ep, &file)) {
                            return self.mode = Mode::Message("your last edit of this file is still uploading".into());
                        }
                        let title = format!("{verb} {}:{}", h.label(), file.display());
                        self.fetch(title, &e.os.clone(), move |local, p| match ops::fetch(&ep, &file, local, p) {
                            Ok(mode) => Ok((n == 4).then_some((ep, file, mode))),
                            Err(e) => Err(e.to_string()),
                        });
                    }
                    Loc::Archive(..) if n == 4 => self.read_only(),
                    Loc::Archive(ix, _) => {
                        let (ix, title) = (ix.clone(), format!("{verb} {}", ix.path.join(&file).display()));
                        self.fetch(title, &e.os.clone(), move |local, p| {
                            let errs = archive::extract(&ix, &[(file, local.to_path_buf())], p);
                            if errs.is_empty() { Ok(None) } else { Err(errs.join("\n")) }
                        });
                    }
                }
            }
            5 | 6 if other_arc || (n == 6 && in_arc) => self.read_only(),
            7 | 8 if in_arc => self.read_only(),
            5 | 6 if !targets.is_empty() => self.transfer_dialog(n == 6, targets, Some(other)),
            7 => self.mode = Mode::Input { title: " Make directory ".into(), text: TextInput::default(), act: Act::Mkdir },
            8 if !targets.is_empty() => {
                let on = if self.panel().loc.is_remote() { format!(" on {}", self.panel().loc.title()) } else { String::new() };
                self.mode = Mode::Confirm { yes: true, msg: format!("Delete {what}{on}?"), act: Act::Delete(targets) }
            }
            9 => self.mode = Mode::Menu { top: if self.active == 0 { 0 } else { 4 }, sel: 0 },
            10 => {
                let msg = match self.jobs.list.len() {
                    0 => "Quit xc?".into(),
                    n => format!("{n} job(s) still running. Cancel them and quit?"),
                };
                self.mode = Mode::Confirm {
                    yes: true,
                    msg,
                    act: Act::Then(Box::new(|app| {
                        app.jobs.cancel_all_and_wait();
                        app.quit = true;
                    })),
                };
            }
            _ => {}
        }
    }

    fn run_menu(&mut self, top: usize, sel: usize, term: &mut DefaultTerminal) {
        match top {
            0 => self.active = 0,
            4 => self.active = 1,
            _ => {}
        }
        match menu::items(top)[sel].cmd {
            menu::Cmd::Key(code, mods) => self.key_normal(KeyEvent::new(code, mods), term),
            menu::Cmd::CtrlX(c) => self.ctrl_x_cmd(c, term),
            menu::Cmd::Sort => {
                let cur = self.panel().sort;
                self.mode = Mode::Sort { sel: ui::SORTS.iter().position(|(k, _)| *k == cur).unwrap_or(0) };
            }
            menu::Cmd::Sftp => {
                let mut hosts = vec!["Other host…".to_string()];
                hosts.extend(recent_hosts());
                for h in menu::ssh_hosts().into_iter().chain(sftp::rclone_remotes().into_iter().map(|r| format!("{r}:"))) {
                    if !hosts.contains(&h) {
                        hosts.push(h);
                    }
                }
                self.mode = Mode::Hosts { sel: 0, hosts };
            }
            menu::Cmd::Select(on) => {
                let title = if on { " Select " } else { " Unselect " };
                self.mode = Mode::Input { title: title.into(), text: TextInput::new("*"), act: Act::Tag(on) };
            }
            menu::Cmd::Invert => self.panel().invert_tags(),
        }
    }

    /// mc's Ctrl-X prefix: c chmod, o chown, l hard link, s symlink, v relative symlink.
    fn ctrl_x_cmd(&mut self, c: char, term: &mut DefaultTerminal) {
        match c {
            'r' => self.bulk_rename(term),
            'c' => self.open_chmod(),
            'o' => self.open_chown(),
            'l' => self.open_link(LinkKind::Hard),
            's' => self.open_link(LinkKind::Sym),
            'v' => self.open_link(LinkKind::RelSym),
            _ => {}
        }
    }
}

fn fnum(c: char) -> u8 {
    if c == '0' { 10 } else { c as u8 - b'0' }
}
