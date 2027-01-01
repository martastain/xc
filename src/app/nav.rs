//! Going places: changing directory, connecting to hosts, Enter, and the command line (`cd` and `z` move the panel).
use super::{App, Mode};
use crate::panel::{self, Loc, Panel};
use crate::sftp::{self, Host};
use crate::state::remember_host;
use crate::vfs::Endpoint;
use crate::{archive, config, menu, shell};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::DefaultTerminal;
use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl App {
    /// Navigate panel `i`. Local/archive listings are read now; remote ones on a thread
    /// (the panel shows "loading…" and keeps its old listing until the result arrives).
    pub(super) fn go(&mut self, i: usize, loc: Loc, select: Option<OsString>) {
        if !loc.is_remote() {
            let zdir = match &loc {
                Loc::Local(d) => Some(d.clone()),
                _ => None,
            };
            match self.panels[i].cd(loc) {
                Err(e) => self.mode = Mode::Message(format!("cd: {e}")),
                Ok(()) => {
                    if let Some(d) = zdir {
                        zoxide_add(d);
                    }
                    if let Some(n) = select {
                        self.panels[i].select(&n);
                    }
                }
            }
            return;
        }
        let p = &mut self.panels[i];
        self.generation += 1;
        p.generation = self.generation;
        p.loading = Some(loc.title());
        let (generation, hidden, tx) = (p.generation, p.show_hidden, self.load_tx.clone());
        std::thread::spawn(move || {
            // connect() hands over the typed path ("." = home, may be relative); resolve it here, off the UI thread
            let loc = match loc {
                Loc::Sftp(h, p) if p.is_relative() => match h.with_ui(|s| s.realpath(&p)) {
                    Ok(real) => Loc::Sftp(h, real),
                    Err(e) => return drop(tx.send((generation, Loc::Sftp(h, p), Err(e), select))),
                },
                l => l,
            };
            let r = panel::list(&loc, hidden);
            let _ = tx.send((generation, loc, r, select));
        });
    }

    pub(super) fn go_active(&mut self, target: Option<(Loc, Option<OsString>)>) {
        if let Some((loc, sel)) = target {
            self.go(self.active, loc, sel);
        }
    }

    /// Connect to a typed or picked address; a bare host name means its home dir.
    pub(super) fn connect_to(&mut self, term: &mut DefaultTerminal, addr: &str) {
        // the fallback also takes "name:" of an rclone remote whose name parse_remote refuses (spaces)
        let (dest, port, path) = sftp::parse_remote(addr).unwrap_or_else(|| (addr.trim_end_matches(':').to_string(), None, String::new()));
        self.connect(term, dest, port, path);
    }

    /// Connect (once per host) and open `path` ("" = remote home) in the active panel.
    /// Auth prompts, if any, happen on the real terminal.
    fn connect(&mut self, term: &mut DefaultTerminal, dest: String, port: Option<u16>, path: String) {
        // shortcut: a configured rclone remote wins over an ssh host of the same name; add a prefix if that bites
        let rclone = port.is_none() && !self.hosts.get(&dest).is_some_and(|h| !h.rclone) && sftp::rclone_remotes().contains(&dest);
        // rclone resolves every path from the remote's root, and a bucket-scoped token (common on R2) can't
        // list the root, so `remote:bucket/x` is served as `rclone serve … remote:bucket`, path /x
        let (dest, path) = match path.trim_matches('/').split_once('/').unwrap_or((path.trim_matches('/'), "")) {
            (b, rest) if rclone && !b.is_empty() => (format!("{dest}:{b}"), format!("/{rest}")),
            _ => (dest, path),
        };
        let key = match port {
            Some(p) => format!("{dest}:{p}"),
            None => dest.clone(),
        };
        let h = match self.hosts.get(&key) {
            Some(h) => h.clone(),
            None => {
                let h = Arc::new(if rclone { Host::rclone(dest) } else { Host::new(dest, port) });
                self.hosts.insert(key, h.clone());
                h
            }
        };
        if !h.master_alive() && h.start_master(true).is_err() {
            let label = h.label();
            let r = shell::suspend(term, || {
                println!("xc: connecting to {label}…");
                h.start_master(false)
            });
            if let Err(e) = r {
                return self.mode = Mode::Message(format!("ssh {}: {e}", h.label()));
            }
        }
        remember_host(h.address());
        let path = if path.is_empty() { ".".to_string() } else { path };
        self.go(self.active, Loc::Sftp(h, PathBuf::from(path)), None);
    }

    /// Typed target → (endpoint, path). `host:path` must be a host we're connected to;
    /// relative paths are relative to the active panel (local or remote); absolute plain paths are local.
    pub(super) fn resolve_dest(&self, text: &str) -> Result<(Endpoint, PathBuf), String> {
        let t = text.trim();
        if let Some((dest, port, path)) = sftp::parse_remote(t)
            && !Path::new(t).exists()
        {
            let key = match port {
                Some(p) => format!("{dest}:{p}"),
                None => dest,
            };
            // a bucket-rooted rclone panel's address is `remote:bucket:/path`
            let (key, path) = match path.split_once(':') {
                Some((b, rest)) if self.hosts.contains_key(&format!("{key}:{b}")) => (format!("{key}:{b}"), rest.to_string()),
                _ => (key, path),
            };
            let h = self.hosts.get(&key).ok_or_else(|| format!("not connected to {key} (open it with cd {key}: first)"))?;
            return Ok((Endpoint::Sftp(h.clone()), normalize(&PathBuf::from(path))));
        }
        match &self.panels[self.active].loc {
            Loc::Sftp(h, dir) if !t.starts_with('/') && !t.starts_with('~') => Ok((Endpoint::Sftp(h.clone()), normalize(&dir.join(t)))),
            _ => Ok((Endpoint::Local, self.resolve(t))),
        }
    }

    fn open_archive(&mut self, path: PathBuf) {
        match self.index(&path) {
            Some(ix) => self.go(self.active, Loc::Archive(ix, PathBuf::new()), None),
            None => self.pending_enter = Some((self.active, path)),
        }
    }

    /// Enter on the panel: dirs open, archives browse, executables run, other files go to xdg-open.
    pub(super) fn open(&mut self, term: &mut DefaultTerminal) {
        let p = &self.panels[self.active];
        match p.current() {
            Some(e) if e.is_dir => {
                let t = p.enter_target();
                self.go_active(t);
            }
            Some(e) if p.loc.is_remote() && archive::detect(&e.name).is_some() => {
                self.mode = Mode::Message("remote archive: copy it to a local panel first (F5)".into());
            }
            Some(e) if !p.loc.is_archive() && archive::detect(&e.name).is_some() => {
                let path = p.loc.child(&e.os);
                self.open_archive(path);
            }
            Some(e) if e.is_exec() && matches!(p.loc, Loc::Local(_)) && shell::is_program(&p.loc.child(&e.os)) => {
                let (cmd, dir) = (format!("./{}", quote(&e.name)), p.loc.shell_dir());
                shell::suspend(term, || shell::run(&cmd, &dir));
                self.reload_all();
            }
            // no GUI session (e.g. over ssh): xdg-open would grab our terminal, so view instead
            Some(e) if matches!(p.loc, Loc::Local(_)) && !e.is_dir && shell::has_display() => {
                shell::open_detached(&p.loc.child(&e.os), &p.loc.shell_dir());
            }
            // shortcut: archive/remote files and no-display sessions fall back to F3; add temp-file opening if wanted
            Some(e) if !e.is_dir => self.key_normal(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE), term),
            _ => {}
        }
    }

    pub(super) fn run_command(&mut self, term: &mut DefaultTerminal) {
        let cmd = self.cmd.take();
        if self.history.last() != Some(&cmd) {
            self.history.push(cmd.clone());
        }
        self.hist = self.history.len();
        self.exec_line(term, cmd);
    }

    pub(super) fn run_user_item(&mut self, i: usize, term: &mut DefaultTerminal) {
        match &config::get().menu[i].run {
            config::Run::Pack => self.start_pack(),
            config::Run::Shell(_) if self.panel().loc.is_archive() => self.read_only(),
            config::Run::Shell(cmd) => {
                let side = |p: &Panel| menu::Side {
                    dir: p.loc.shell_dir().display().to_string(),
                    file: p.current().filter(|e| !e.is_up()).map(|e| e.name.clone()).unwrap_or_default(),
                    // shortcut: non-UTF-8 names go in lossily; rename such files first
                    tagged: p.entries.iter().filter(|e| p.tagged.contains(&e.os)).map(|e| e.name.clone()).collect(),
                };
                let line = menu::expand(cmd, &side(&self.panels[self.active]), &side(&self.panels[self.active ^ 1]), quote);
                self.exec_line(term, line);
            }
        }
    }

    /// Run a command line in the active panel: cd/z built-ins, else the shell (over ssh on remote panels).
    fn exec_line(&mut self, term: &mut DefaultTerminal, cmd: String) {
        let t = cmd.trim();
        let mut words: Vec<&str> = t.split_whitespace().collect();
        let z = if words.is_empty() { "" } else { words.remove(0) };
        if z == "z" || z == "zi" {
            if z == "z" && words.is_empty() {
                return self.go(self.active, Loc::Local(PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/".into()))), None);
            }
            let mut c = std::process::Command::new("zoxide");
            c.arg("query").args((z == "zi").then_some("-i")).arg("--").args(&words);
            // zi: fzf draws on /dev/tty, the pick comes back on stdout
            let out = if z == "zi" { shell::suspend(term, || c.stderr(std::process::Stdio::inherit()).output()) } else { c.output() };
            return match out {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.mode = Mode::Message("zoxide not found".into()),
                Err(e) => self.mode = Mode::Message(format!("{z}: {e}")),
                Ok(o) if o.status.success() => {
                    let d = String::from_utf8_lossy(&o.stdout).trim_end_matches('\n').to_string();
                    self.go(self.active, Loc::Local(PathBuf::from(d)), None)
                }
                Ok(_) if z == "zi" => {} // Esc in the picker
                Ok(_) => self.mode = Mode::Message(format!("z: no match for '{}'", words.join(" "))),
            };
        }
        if t == "cd" || t.starts_with("cd ") {
            let arg = t[2..].trim().trim_matches(|c| c == '\'' || c == '"');
            if let Some((dest, port, path)) = sftp::parse_remote(arg).filter(|_| !Path::new(arg).exists()) {
                return self.connect(term, dest, port, path);
            }
            let target = match (arg, self.panel().loc.clone()) {
                ("", _) => Loc::Local(PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/".into()))),
                ("-", _) => match self.panel().prev.clone() {
                    Some(d) => d,
                    None => return,
                },
                ("~", Loc::Sftp(h, _)) => match h.with_ui(|s| s.realpath(Path::new("."))) {
                    Ok(home) => Loc::Sftp(h, home),
                    Err(e) => return self.mode = Mode::Message(format!("cd: {e}")),
                },
                (a, Loc::Sftp(h, dir)) => Loc::Sftp(h, normalize(&dir.join(a))),
                (a, _) => Loc::Local(self.resolve(a)),
            };
            return self.go(self.active, target, None);
        }
        if let Loc::Sftp(h, _) = self.panel().loc.clone()
            && h.rclone
        {
            self.mode = Mode::Message("no shell on an rclone remote: commands only run locally or over ssh".into());
        } else if let Loc::Sftp(h, dir) = self.panel().loc.clone() {
            let c = h.remote_cmd(&dir, Some(&cmd));
            let label = h.label();
            shell::suspend(term, || {
                println!("{label}:{}$ {cmd}", dir.display());
                shell::run_and_wait(c)
            });
        } else {
            let dir = self.panel().loc.shell_dir();
            shell::suspend(term, || shell::run(&cmd, &dir));
        }
        self.reload_all();
    }

    /// `~` expansion, relative to the active panel, `.`/`..` folded.
    pub(super) fn resolve(&self, s: &str) -> PathBuf {
        let s = s.trim();
        let home = env::var("HOME").unwrap_or_default();
        let p = match s.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => PathBuf::from(format!("{home}{rest}")),
            _ => PathBuf::from(s),
        };
        normalize(&self.panels[self.active].loc.shell_dir().join(p))
    }
}

/// Teach zoxide about dirs visited in xc; optional, so errors (not installed) are ignored.
fn zoxide_add(dir: PathBuf) {
    use std::process::{Command, Stdio};
    std::thread::spawn(move || Command::new("zoxide").arg("add").arg("--").arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status());
}

/// Shell-quote a name only when it needs it.
pub(super) fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "._-+/@%:,=".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

pub(super) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => drop(out.pop()),
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote("plain.txt"), "plain.txt");
        assert_eq!(quote("my file"), "'my file'");
        assert_eq!(quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn normalizing() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(normalize(Path::new("/..")), PathBuf::from("/"));
    }
}
