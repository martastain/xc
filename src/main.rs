mod archive;
mod config;
mod form;
mod input;
mod jobs;
mod menu;
mod ops;
mod panel;
mod preview;
mod sftp;
mod shell;
mod ui;
mod vfs;

use notify::{EventKind, RecursiveMode, Watcher};
use archive::Index;
use form::{Form, LinkKind};
use input::TextInput;
use jobs::Jobs;
use panel::{Loc, Panel, SortKey};
use ratatui::text::Line;
use sftp::Host;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use vfs::Endpoint;
use std::sync::Arc;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::DefaultTerminal;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{env, fs};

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

pub enum Act {
    Copy(Vec<PathBuf>),
    Move(Vec<PathBuf>),
    Delete(Vec<PathBuf>),
    Mkdir,
    Tag(bool),
    Pack(PathBuf, Vec<PathBuf>), // base dir, sources
    Connect,
    Then(Box<dyn FnOnce(&mut App)>),
}

pub enum Mode {
    Normal,
    Input { title: String, text: TextInput, act: Act },
    Confirm { msg: String, act: Act, yes: bool }, // yes: focus on [ Yes ]
    Message(String),
    Form(form::Form),
    Sort { sel: usize },
    Jobs { sel: usize },
    Menu { top: usize, sel: usize },
    Hosts { sel: usize, hosts: Vec<String> }, // index 0 = "Other…"
    UserMenu { sel: usize },                  // F2, items in config::get().menu
}

/// What a click on a dialog/menu region does (first matching rect wins).
#[derive(Clone, Copy)]
pub enum Hit {
    Key(KeyCode),  // a button: same as pressing that key
    Row(usize),    // list/menu item: select it, then Enter (Jobs: select only)
    Top(usize),    // F9 bar title
    Field(usize),  // text field; value = chars scrolled off the left
    Inside,        // the dialog itself: swallow the click (outside = Esc)
    Item(usize, usize), // form item; for a text field also the chars scrolled off the left
}

/// Result of a background (remote) listing: generation, location, entries, cursor target.
type Load = (u64, Loc, std::io::Result<Vec<panel::Entry>>, Option<OsString>);

pub struct App {
    pub panels: [Panel; 2],
    pub active: usize,
    pub cmd: TextInput,
    pub mode: Mode,
    pub show_keybar: bool,
    pub jobs: Jobs,
    pub quick_view: bool,
    pub preview: Option<(String, Vec<Line<'static>>)>, // (cache key, lines)
    pub qv_focus: bool,  // Tab moved the keys to the quick view: they scroll it
    pub qv_scroll: usize,
    pub qv_area: ratatui::layout::Rect,
    pub pending_enter: Option<(usize, PathBuf)>,        // panel waiting for an archive index
    pub indexes: HashMap<PathBuf, Arc<Index>>,
    indexing: HashSet<PathBuf>,
    ix_tx: mpsc::Sender<(PathBuf, std::io::Result<Index>)>,
    ix_rx: mpsc::Receiver<(PathBuf, std::io::Result<Index>)>,
    pub bat_tx: mpsc::Sender<(String, std::ops::Range<usize>, Vec<Line<'static>>)>,
    bat_rx: mpsc::Receiver<(String, std::ops::Range<usize>, Vec<Line<'static>>)>,
    hosts: HashMap<String, Arc<Host>>,
    generation: u64, // of the last remote listing started, in either panel
    load_tx: mpsc::Sender<Load>,
    load_rx: mpsc::Receiver<Load>,
    size_tx: mpsc::Sender<(Loc, OsString, Option<u64>)>, // Ctrl-Space: dir measured; None = cancelled or failed
    size_rx: mpsc::Receiver<(Loc, OsString, Option<u64>)>,
    fetch_tx: mpsc::Sender<Fetched>,
    fetch_rx: mpsc::Receiver<Fetched>,
    fetched: Vec<Fetched>,
    waiting: Option<String>, // F3/F4 job (title) whose file opens as soon as it's there; any key or click clears it
    notices: Vec<String>,
    history: Vec<String>,
    hist: usize,
    esc: Option<Instant>,
    ctrl_x: bool, // mc's Ctrl-X prefix is pending
    last_click: Option<(Instant, usize, usize)>, // panel, row: for double-click
    hits: Vec<(ratatui::layout::Rect, Hit)>, // click targets of the open dialog/menu, set by the UI
    drag_tag: Option<bool>,                       // right-drag in progress: mark (true) or unmark rows passed
    quit: bool,
}

fn main() -> std::io::Result<()> {
    if env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("xc {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let cwd = env::current_dir().unwrap_or_else(|_| "/".into());
    let (ix_tx, ix_rx) = mpsc::channel();
    let (bat_tx, bat_rx) = mpsc::channel();
    let (load_tx, load_rx) = mpsc::channel();
    let (size_tx, size_rx) = mpsc::channel();
    let (fetch_tx, fetch_rx) = mpsc::channel();
    let mut app = App {
        panels: [Panel::new(cwd.clone()), Panel::new(cwd)],
        active: 0,
        cmd: TextInput::default(),
        mode: Mode::Normal,
        show_keybar: false,
        jobs: Jobs::new(),
        quick_view: false,
        preview: None,
        qv_focus: false,
        qv_scroll: 0,
        qv_area: Default::default(),
        pending_enter: None,
        indexes: HashMap::new(),
        indexing: HashSet::new(),
        ix_tx,
        ix_rx,
        bat_tx,
        bat_rx,
        hosts: HashMap::new(),
        generation: 0,
        load_tx,
        load_rx,
        size_tx,
        size_rx,
        fetch_tx,
        fetch_rx,
        fetched: Vec::new(),
        waiting: None,
        notices: Vec::new(),
        history: Vec::new(),
        hist: 0,
        esc: None,
        ctrl_x: false,
        last_click: None,
        drag_tag: None,
        hits: Vec::new(),
        quit: false,
    };
    load_state(&mut app);
    app.notices.extend(config::load());
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(tx).ok();
    let mut watched: Vec<PathBuf> = Vec::new();

    let mut term = ratatui::init();
    shell::mouse(true);
    while !app.quit {
        let want: Vec<PathBuf> = app.panels.iter().filter_map(|p| p.loc.watch_dir()).collect();
        if want != watched {
            if let Some(w) = watcher.as_mut() {
                for d in &watched {
                    let _ = w.unwatch(d);
                }
                for d in &want {
                    let _ = w.watch(d, RecursiveMode::NonRecursive);
                }
            }
            watched = want;
        }
        term.draw(|f| ui::draw(f, &mut app))?;
        // handle everything queued before redrawing: mouse motion arrives in floods
        // faster ticks while a panel loads, so the spinner turns
        let mut wait = Duration::from_millis(match &app.waiting {
            Some(_) => 30, // small files should open at once
            None if app.panels.iter().any(|p| p.loading.is_some() || !p.measuring.is_empty()) => 100,
            None => 250,
        });
        while event::poll(wait)? {
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => app.key(k, &mut term),
                Event::Mouse(m) => app.mouse(m, &mut term),
                _ => {}
            }
            wait = Duration::ZERO;
            if app.quit {
                break;
            }
        }
        // our own read_dir triggers Access events; ignore those or we'd reload forever
        // count, not any: it must empty the queue, a big copy leaves thousands of events in it
        let dirty = rx.try_iter().filter(|e| e.as_ref().is_ok_and(|e| !matches!(e.kind, EventKind::Access(_)))).count() > 0;
        if dirty {
            // only local dirs are watched; remote panels skip themselves here
            app.panels.iter_mut().for_each(Panel::reload);
        }
        app.background();
        if !app.quit {
            app.open_fetched(&mut term);
        }
    }
    shell::mouse(false);
    ratatui::restore();
    // jobs cancelled by quitting report here, e.g. where an edit that wasn't uploaded is kept
    if let Mode::Message(m) = &app.mode {
        eprintln!("{m}");
    }
    app.notices.iter().for_each(|n| eprintln!("{n}"));
    save_state(&app);
    Ok(())
}

/// Teach zoxide about dirs visited in xc; optional, so errors (not installed) are ignored.
fn zoxide_add(dir: PathBuf) {
    use std::process::{Command, Stdio};
    std::thread::spawn(move || Command::new("zoxide").arg("add").arg("--").arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status());
}

/// UI toggles kept across restarts: $XDG_STATE_HOME/xc/state, key=value lines.
fn state_path() -> PathBuf {
    let base = env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("xc/state")
}

/// Last used connections, newest first, one address per line. Own file, rewritten on every connect,
/// so several running xc's don't overwrite each other's entries on exit.
fn recent_path() -> PathBuf {
    state_path().with_file_name("recent")
}

fn recent_hosts() -> Vec<String> {
    fs::read_to_string(recent_path()).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(String::from).collect()
}

fn remember_host(addr: String) {
    let path = recent_path();
    // best effort, like save_state
    let _ = path.parent().map(fs::create_dir_all);
    let _ = fs::write(path, push_recent(recent_hosts(), addr).join("\n"));
}

fn push_recent(mut list: Vec<String>, addr: String) -> Vec<String> {
    list.retain(|a| *a != addr);
    list.insert(0, addr);
    list.truncate(20);
    list
}

fn load_state(app: &mut App) {
    let Ok(text) = fs::read_to_string(state_path()) else { return };
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let on = v.trim() == "1";
        match k.trim() {
            "hidden" => app.panels.iter_mut().for_each(|p| p.show_hidden = on),
            "keybar" => app.show_keybar = on,
            _ => {}
        }
    }
    for p in &mut app.panels {
        if !p.show_hidden {
            p.reload();
        }
    }
}

fn save_state(app: &App) {
    let b = |x: bool| x as u8;
    let text = format!("hidden={}\nkeybar={}\n", b(app.panels[0].show_hidden), b(app.show_keybar));
    let path = state_path();
    // best effort: failing to remember a toggle isn't worth an error on exit
    let _ = path.parent().map(fs::create_dir_all);
    let _ = fs::write(path, text);
}

impl App {
    fn panel(&mut self) -> &mut Panel {
        &mut self.panels[self.active]
    }

    fn reload_all(&mut self) {
        for i in 0..2 {
            let p = &mut self.panels[i];
            if p.loc.is_remote() {
                let (loc, keep) = (p.loc.clone(), p.current().map(|e| e.os.clone()));
                self.go(i, loc, keep);
            } else {
                p.reload();
            }
        }
    }

    /// Navigate panel `i`. Local/archive listings are read now; remote ones on a thread
    /// (the panel shows "loading…" and keeps its old listing until the result arrives).
    fn go(&mut self, i: usize, loc: Loc, select: Option<OsString>) {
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

    fn go_active(&mut self, target: Option<(Loc, Option<OsString>)>) {
        if let Some((loc, sel)) = target {
            self.go(self.active, loc, sel);
        }
    }

    /// Connect to a typed or picked address; a bare host name means its home dir.
    fn connect_to(&mut self, term: &mut DefaultTerminal, addr: &str) {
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
    fn resolve_dest(&self, text: &str) -> Result<(Endpoint, PathBuf), String> {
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

    /// Collect finished jobs and archive indexes; surface errors once no dialog is open.
    fn background(&mut self) {
        let done = self.jobs.poll();
        if !done.is_empty() {
            self.reload_all();
        }
        for (title, errs) in done.into_iter().filter(|(_, e)| !e.is_empty()) {
            let more = if errs.len() > 12 { format!("\n… and {} more", errs.len() - 12) } else { String::new() };
            self.notices.push(format!("{title}:\n{}{more}", errs[..errs.len().min(12)].join("\n")));
        }
        while let Ok((path, r)) = self.ix_rx.try_recv() {
            self.indexing.remove(&path);
            let waiting = self.pending_enter.as_ref().is_some_and(|(_, p)| *p == path);
            match r {
                Ok(ix) => {
                    let ix = Arc::new(ix);
                    self.indexes.insert(path, ix.clone());
                    if let Some((i, _)) = self.pending_enter.take().filter(|_| waiting) {
                        if let Err(e) = self.panels[i].cd(Loc::Archive(ix.clone(), PathBuf::new())) {
                            self.notices.push(format!("archive: {e}"));
                        } else if ix.unsafe_skipped > 0 {
                            self.notices.push(format!("{} unsafe entries (absolute or ../ paths) hidden", ix.unsafe_skipped));
                        }
                    }
                }
                Err(e) if waiting => {
                    self.pending_enter = None;
                    self.notices.push(format!("{}: {e}", path.display()));
                }
                Err(_) => {}
            }
        }
        while let Ok((generation, loc, r, select)) = self.load_rx.try_recv() {
            // found by generation, not by index: the panels may have been swapped meanwhile
            let Some(p) = self.panels.iter_mut().find(|p| p.loading.is_some() && p.generation == generation) else {
                continue; // superseded by a later navigation
            };
            p.loading = None;
            match r {
                Ok(entries) if p.loc == loc => {
                    p.reload_with(entries);
                    if let Some(n) = select {
                        p.select(&n);
                    }
                }
                Ok(entries) => {
                    p.set_listing(loc, entries);
                    if let Some(n) = select {
                        p.select(&n);
                    }
                }
                Err(e) => self.notices.push(format!("{}: {e}", loc.title())),
            }
        }
        while let Ok((loc, dir, size)) = self.size_rx.try_recv() {
            for p in self.panels.iter_mut().filter(|p| p.loc == loc) {
                p.measuring.remove(&dir);
                if let Some(s) = size {
                    p.dir_sizes.insert(dir.clone(), s);
                }
            }
        }
        // bat finished: swap highlighted lines in if the quick view still shows that file
        while let Ok((key, range, lines)) = self.bat_rx.try_recv() {
            if let Some((_, l)) = self.preview.as_mut().filter(|(k, _)| *k == key) {
                l.splice(range, lines);
            }
        }
        if matches!(self.mode, Mode::Normal) && !self.notices.is_empty() {
            self.mode = Mode::Message(self.notices.remove(0));
        }
    }

    /// F3/F4 on a file that isn't local: a job runs `get` to put it in a temp dir, then `open_fetched`
    /// opens it. `get` returns what F4 needs to upload it again.
    fn fetch(&mut self, title: String, name: &std::ffi::OsStr, get: impl FnOnce(&Path, &jobs::Progress) -> Result<Option<(Endpoint, PathBuf, u32)>, String> + Send + 'static) {
        self.waiting = Some(title.clone());
        if self.jobs.list.iter().any(|j| j.title == title) {
            return; // pressed again while it's on the way
        }
        let tmp = match TmpDir::new() {
            Ok(t) => t,
            Err(e) => return self.mode = Mode::Message(format!("temp dir: {e}")),
        };
        let (tx, local) = (self.fetch_tx.clone(), tmp.0.join(name));
        self.jobs.spawn(title.clone(), move |p| match get(&local, p) {
            Ok(upload) => {
                let _ = tx.send(Fetched { title, tmp, local, upload });
                Vec::new()
            }
            Err(e) => vec![e],
        });
    }

    /// Open fetched files: at once if the user is still waiting for it, else ask first.
    fn open_fetched(&mut self, term: &mut DefaultTerminal) {
        self.fetched.extend(self.fetch_rx.try_iter());
        if self.fetched.is_empty() || !matches!(self.mode, Mode::Normal) {
            return;
        }
        let f = self.fetched.remove(0);
        if self.waiting.as_ref() != Some(&f.title) {
            let msg = format!("{}: ready. Open it now?", f.title);
            let go = move |app: &mut App| {
                app.waiting = Some(f.title.clone());
                app.fetched.insert(0, f);
            };
            return self.mode = Mode::Confirm { yes: true, msg, act: Act::Then(Box::new(go)) };
        }
        self.waiting = None;
        let Fetched { tmp, local, upload, .. } = f;
        let mtime = || fs::metadata(&local).and_then(|m| m.modified());
        let before = mtime().ok();
        let (var, fb) = viewer(upload.is_some());
        shell::suspend(term, || shell::open_with(var, fb, &local, &tmp.0));
        let Some((ep, file, mode)) = upload else { return };
        match mtime() {
            Err(e) => return self.mode = Mode::Message(format!("{}: {e}", local.display())),
            Ok(t) if Some(t) == before => return,
            Ok(_) => {}
        }
        // the only copy of the user's edit: it goes away only once the upload succeeded
        let dir = tmp.keep();
        self.jobs.spawn(upload_title(&ep, &file), move |p| match ops::store(&ep, &local, &file, mode, p) {
            Ok(()) => {
                let _ = fs::remove_dir_all(dir);
                Vec::new()
            }
            Err(e) => vec![not_uploaded(&e, &local)],
        });
    }

    /// Cached index if the archive hasn't changed since, otherwise start reading it.
    pub fn index(&mut self, path: &Path) -> Option<Arc<Index>> {
        let mtime = fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some(ix) = self.indexes.get(path).filter(|ix| Some(ix.mtime) == mtime) {
            return Some(ix.clone());
        }
        if self.indexing.insert(path.to_path_buf()) {
            let (tx, path) = (self.ix_tx.clone(), path.to_path_buf());
            std::thread::spawn(move || {
                let r = Index::read(&path);
                let _ = tx.send((path, r));
            });
        }
        None
    }

    fn open_archive(&mut self, path: PathBuf) {
        match self.index(&path) {
            Some(ix) => self.go(self.active, Loc::Archive(ix, PathBuf::new()), None),
            None => self.pending_enter = Some((self.active, path)),
        }
    }

    /// Ctrl-Space (mc): measure tagged dirs, else the dir under the cursor.
    fn measure_dirs(&mut self) {
        let p = &mut self.panels[self.active];
        let Some(ep) = p.loc.endpoint() else { return self.read_only() };
        let picked: Vec<&panel::Entry> = if p.tagged.is_empty() { p.current().into_iter().collect() } else { p.entries.iter().filter(|e| p.tagged.contains(&e.os)).collect() };
        let dirs: Vec<OsString> = picked.into_iter().filter(|e| e.is_dir && !e.is_up() && !p.measuring.contains(&e.os)).map(|e| e.os.clone()).collect();
        if dirs.is_empty() {
            return;
        }
        p.measuring.extend(dirs.iter().cloned());
        let (loc, tx) = (p.loc.clone(), self.size_tx.clone());
        let title = format!("Size of {}", what(&dirs.iter().map(|d| loc.child(d)).collect::<Vec<_>>()));
        self.jobs.spawn(title, move |p| {
            let mut errs = Vec::new();
            let mut v = ep.open().map_err(|e| errs.push(format!("connect: {e}"))).ok();
            for d in dirs {
                let size = v.as_mut().map(|v| ops::measure(v, &loc.child(&d), p, &mut errs)).filter(|_| !p.cancelled());
                let _ = tx.send((loc.clone(), d, size));
            }
            errs
        });
    }

    fn read_only(&mut self) {
        self.mode = Mode::Message("archive is read-only (F5 copies files out of it)".into());
    }

    fn key(&mut self, k: KeyEvent, term: &mut DefaultTerminal) {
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

    fn key_normal(&mut self, k: KeyEvent, term: &mut DefaultTerminal) {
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

    fn exec(&mut self, act: Act, text: String, term: &mut DefaultTerminal) {
        match act {
            Act::Copy(srcs) | Act::Move(srcs) if text.trim().is_empty() => drop(srcs),
            Act::Copy(srcs) => self.transfer(&srcs, &text, false),
            Act::Move(srcs) => self.transfer(&srcs, &text, true),
            Act::Then(f) => f(self),
            Act::Delete(paths) => {
                let Some(ep) = self.panel().loc.endpoint() else { return self.read_only() };
                let title = format!("Delete {}", what(&paths));
                self.panel().tagged.clear();
                self.jobs.spawn(title, move |p| ops::delete(&ep, &paths, p));
            }
            Act::Pack(_, srcs) if text.trim().is_empty() => drop(srcs),
            Act::Pack(base, srcs) => {
                let out = self.resolve(&text);
                let go = move |app: &mut App| {
                    let title = format!("Pack {}", out.file_name().unwrap_or_default().to_string_lossy());
                    app.panels[app.active].tagged.clear();
                    app.jobs.spawn(title, move |p| archive::pack(&base, &srcs, &out, p));
                };
                if fs::symlink_metadata(self.resolve(&text)).is_ok() {
                    self.mode = Mode::Confirm { yes: true, msg: format!("{} exists. Overwrite?", text.trim()), act: Act::Then(Box::new(go)) };
                } else {
                    go(self);
                }
            }
            Act::Mkdir if text.trim().is_empty() => {}
            Act::Mkdir => {
                let (ep, d) = match self.resolve_dest(&text) {
                    Ok(x) => x,
                    Err(e) => return self.mode = Mode::Message(e),
                };
                match ep.mkdir(&d) {
                    Err(e) => self.mode = Mode::Message(format!("mkdir: {e}")),
                    Ok(()) => {
                        let (loc, name) = (self.panel().loc.clone(), d.file_name().map(|n| n.to_os_string()));
                        self.go(self.active, loc, name);
                        if self.panels[self.active ^ 1].loc.is_remote() || !self.panel().loc.is_remote() {
                            self.panels[self.active ^ 1].reload();
                        }
                    }
                }
            }
            Act::Tag(on) => self.panel().tag_glob(text.trim(), on),
            Act::Connect if text.trim().is_empty() => {}
            Act::Connect => self.connect_to(term, text.trim()),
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

    fn start_pack(&mut self) {
        let p = &self.panels[self.active];
        let Loc::Local(dir) = &p.loc else {
            return self.mode = Mode::Message("only local files can be packed".into());
        };
        let mut srcs = p.targets();
        let mut base = dir.clone();
        if srcs.is_empty() {
            // nothing selected, cursor on "..": pack the current dir itself
            srcs = vec![dir.clone()];
            base = dir.parent().unwrap_or(Path::new("/")).to_path_buf();
        }
        let name = match srcs.as_slice() {
            [one] => one.file_name().map_or("archive".into(), |n| n.to_string_lossy().into_owned()),
            _ => dir.file_name().map_or("archive".into(), |n| n.to_string_lossy().into_owned()),
        };
        let other = &self.panels[self.active ^ 1].loc;
        let to = if let Loc::Local(o) = other { o.clone() } else { dir.clone() };
        self.mode = Mode::Input {
            title: format!(" Pack {} to (.zip .tar.gz .tar.xz .tar.zst …): ", what(&srcs)),
            text: TextInput::new(to.join(format!("{name}.tar.gz")).display().to_string()),
            act: Act::Pack(base, srcs),
        };
    }

    /// F5/F6 dialog. A single source gets its name prefilled, so renaming on the way is a small edit;
    /// `dir: None` (Shift-F5/F6, mc) = just the name, i.e. copy/rename within this dir.
    fn transfer_dialog(&mut self, mv: bool, targets: Vec<PathBuf>, dir: Option<String>) {
        let name = match &targets[..] {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()),
            _ => None,
        };
        let text = match (dir, name) {
            (Some(d), Some(n)) => format!("{}/{n}", d.trim_end_matches('/')),
            (Some(d), None) => d,
            (None, n) => n.unwrap_or_default(),
        };
        let what = what(&targets);
        let (verb, act) = if mv { ("Move", Act::Move(targets)) } else { ("Copy", Act::Copy(targets)) };
        self.mode = Mode::Input { title: format!(" {verb} {what} to: "), text: TextInput::new(text), act };
    }

    fn shift_transfer(&mut self, mv: bool) {
        let p = &self.panels[self.active];
        let (targets, here) = (p.targets(), p.loc.address());
        match () {
            _ if p.loc.is_archive() => self.read_only(),
            _ if targets.is_empty() => {}
            _ if targets.len() > 1 => self.transfer_dialog(mv, targets, Some(here)),
            _ => self.transfer_dialog(mv, targets, None),
        }
    }

    fn transfer(&mut self, srcs: &[PathBuf], dest: &str, mv: bool) {
        let (dep, dest) = match self.resolve_dest(dest) {
            Ok(x) => x,
            Err(e) => return self.mode = Mode::Message(e),
        };
        let src = self.panel().loc.clone();
        if src.is_archive() && !matches!(dep, Endpoint::Local) {
            return self.mode = Mode::Message("archives extract to local dirs only (for now)".into());
        }
        // `dir/foo` for a single `foo` names the target itself (the prefilled case), never `dir/foo/foo`
        let exact = matches!(srcs, [one] if one.file_name() == dest.file_name());
        let unknown = |e: std::io::Error| Mode::Message(format!("can't check the target: {e}\nNothing was done; try again."));
        let into_dir = !exact
            && match dep.lookup(&dest, true) {
                Ok(m) => m.is_some_and(|m| m.is_dir),
                Err(e) => return self.mode = unknown(e),
            };
        let same = src.endpoint().is_some_and(|e| e.same(&dep));
        let pairs = match ops::plan(srcs, &dest, into_dir, same) {
            Err(e) => return self.mode = Mode::Message(e),
            Ok(p) => p,
        };
        let mut n_conflicts = 0;
        for (_, d) in &pairs {
            match dep.lookup(d, false) {
                Ok(m) => n_conflicts += m.is_some() as usize,
                Err(e) => return self.mode = unknown(e),
            }
        }
        let title = format!("{} {}", if mv { "Move" } else { "Copy" }, what(srcs));
        let go = move |app: &mut App| {
            app.panels[app.active].tagged.clear();
            match src {
                Loc::Archive(ix, _) => app.jobs.spawn(title.replacen("Copy", "Extract", 1), move |p| archive::extract(&ix, &pairs, p)),
                loc => {
                    let sep = loc.endpoint().expect("not an archive");
                    app.jobs.spawn(title, move |p| ops::run(&sep, &dep, &pairs, mv, p))
                }
            }
        };
        match n_conflicts {
            0 => go(self),
            n => self.mode = Mode::Confirm { yes: true, msg: format!("{n} target(s) already exist. Overwrite?"), act: Act::Then(Box::new(go)) },
        }
    }

    /// Mouse, panels only: click = cursor (double-click = Enter), right-click/drag = mark (mc),
    /// wheel = move, header click = sort (again = reverse). Shift+drag still selects text in most terminals.
    fn mouse(&mut self, m: MouseEvent, term: &mut DefaultTerminal) {
        if matches!(m.kind, MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
            self.waiting = None;
        }
        if !matches!(self.mode, Mode::Normal) {
            return self.mouse_dialog(m, term);
        }
        if let (MouseEventKind::Drag(MouseButton::Right), Some(on)) = (m.kind, self.drag_tag) {
            let p = &mut self.panels[self.active];
            let l = p.list_area;
            // past the top/bottom edge: scroll one row at a time, like mc
            let row = if m.row < l.y { p.offset.saturating_sub(1) } else { p.offset + (m.row - l.y).min(l.height) as usize };
            p.cursor = row.min(p.entries.len().saturating_sub(1));
            return p.set_tag(on);
        }
        if let MouseEventKind::Up(_) = m.kind {
            self.drag_tag = None;
        }
        let pos = ratatui::layout::Position::new(m.column, m.row);
        if self.quick_view && self.qv_area.contains(pos) {
            match m.kind {
                MouseEventKind::ScrollDown => self.qv_scroll += 3,
                MouseEventKind::ScrollUp => self.qv_scroll = self.qv_scroll.saturating_sub(3),
                MouseEventKind::Down(_) => self.qv_focus = true,
                _ => {}
            }
            return;
        }
        let Some(i) = (0..2).find(|&i| self.panels[i].area.contains(pos)) else { return };
        if let MouseEventKind::Down(_) = m.kind {
            self.qv_focus = false;
        }
        let p = &mut self.panels[i];
        let l = p.list_area;
        if !l.contains(pos) {
            if let MouseEventKind::Down(_) = m.kind {
                self.active = i;
                if m.row + 1 == l.y {
                    // header: Name | Size (7) | Modified (12), one space between columns
                    let key = match l.right().saturating_sub(m.column) {
                        0..=12 => SortKey::Mtime,
                        13..=20 => SortKey::Size,
                        _ => SortKey::Name,
                    };
                    p.set_sort(key);
                }
            }
            return;
        }
        let row = (m.row - l.y) as usize + p.offset;
        match m.kind {
            MouseEventKind::ScrollDown => p.move_by(3),
            MouseEventKind::ScrollUp => p.move_by(-3),
            MouseEventKind::Down(b) if row < p.entries.len() => {
                self.active = i;
                p.search = None;
                p.cursor = row;
                if b == MouseButton::Right {
                    let on = p.current().is_some_and(|e| !p.tagged.contains(&e.os));
                    p.set_tag(on);
                    self.drag_tag = Some(on);
                } else if b == MouseButton::Left {
                    let dbl = self.last_click.is_some_and(|(t, pi, r)| pi == i && r == row && t.elapsed() < Duration::from_millis(400));
                    self.last_click = if dbl { None } else { Some((Instant::now(), i, row)) };
                    if dbl {
                        self.open(term);
                    }
                }
            }
            MouseEventKind::Down(_) => self.active = i,
            _ => {}
        }
    }

    fn mouse_dialog(&mut self, m: MouseEvent, term: &mut DefaultTerminal) {
        let press = |app: &mut App, code, term: &mut DefaultTerminal| app.key(KeyEvent::new(code, KeyModifiers::NONE), term);
        match m.kind {
            MouseEventKind::ScrollUp => return press(self, KeyCode::Up, term),
            MouseEventKind::ScrollDown => return press(self, KeyCode::Down, term),
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return,
        }
        let pos = ratatui::layout::Position::new(m.column, m.row);
        let hit = self.hits.iter().find(|(r, _)| r.contains(pos)).copied();
        match hit {
            None => press(self, KeyCode::Esc, term),
            Some((_, Hit::Inside)) => {}
            Some((_, Hit::Key(k))) => press(self, k, term),
            Some((_, Hit::Top(t))) => self.mode = Mode::Menu { top: t, sel: 0 },
            Some((r, Hit::Field(skip))) => {
                if let Mode::Input { text, .. } = &mut self.mode {
                    let col = (m.column - r.x) as usize + skip;
                    text.cur = text.text.char_indices().nth(col).map_or(text.text.len(), |(i, _)| i);
                }
            }
            Some((r, Hit::Item(i, skip))) => {
                if let Mode::Form(mut fm) = std::mem::replace(&mut self.mode, Mode::Normal) {
                    let col = m.column.saturating_sub(r.x) as usize + skip;
                    match fm.click(i, col) {
                        form::Outcome::Stay => self.mode = Mode::Form(fm),
                        form::Outcome::Cancel => {}
                        form::Outcome::Submit => self.submit_form(fm),
                    }
                }
            }
            Some((_, Hit::Row(i))) => {
                match &mut self.mode {
                    Mode::Jobs { sel } => return *sel = i,
                    Mode::Hosts { sel, .. } | Mode::Sort { sel } | Mode::Menu { sel, .. } | Mode::UserMenu { sel } => *sel = i,
                    _ => return,
                }
                press(self, KeyCode::Enter, term)
            }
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

    /// Oil-style rename: tagged files (else the whole dir) as lines in $EDITOR; saved lines = new names.
    fn bulk_rename(&mut self, term: &mut DefaultTerminal) {
        let p = &self.panels[self.active];
        let Loc::Local(dir) = p.loc.clone() else {
            return self.mode = Mode::Message("bulk rename works on local dirs only".into());
        };
        let ents: Vec<_> = p.entries.iter().filter(|e| !e.is_up() && (p.tagged.is_empty() || p.tagged.contains(&e.os))).collect();
        // shortcut: names that aren't UTF-8 or contain a newline can't round-trip through a text file; refused
        if ents.iter().any(|e| e.os.to_str().is_none_or(|n| n.contains('\n'))) {
            return self.mode = Mode::Message("some names aren't plain text (non-UTF-8 or newline): rename them one by one".into());
        }
        let old: Vec<String> = ents.iter().map(|e| e.name.clone()).collect();
        if old.is_empty() {
            return;
        }
        let tmp = match TmpDir::new() {
            Ok(t) => t,
            Err(e) => return self.mode = Mode::Message(format!("temp dir: {e}")),
        };
        let file = tmp.0.join("names.txt");
        if let Err(e) = fs::write(&file, old.join("\n") + "\n") {
            return self.mode = Mode::Message(format!("{}: {e}", file.display()));
        }
        shell::suspend(term, || shell::open_with("EDITOR", "vi", &file, &dir));
        let edited = fs::read_to_string(&file);
        let pairs = match edited.map_err(|e| e.to_string()).and_then(|t| ops::rename_plan(&dir, &old, &t)) {
            Ok(p) if p.is_empty() => return,
            Ok(p) => p,
            Err(e) => return self.mode = Mode::Message(format!("Nothing renamed: {e}")),
        };
        let mut msg = format!("Rename {} file(s)?\n", pairs.len());
        for (o, n) in pairs.iter().take(12) {
            msg += &format!("\n{o} → {n}");
        }
        if pairs.len() > 12 {
            msg += &format!("\n… and {} more", pairs.len() - 12);
        }
        let go = move |app: &mut App| {
            let errs = ops::rename_apply(&dir, &pairs);
            app.panel().tagged.clear();
            app.reload_all();
            if !errs.is_empty() {
                app.mode = Mode::Message(errs.join("\n"));
            }
        };
        self.mode = Mode::Confirm { yes: true, msg, act: Act::Then(Box::new(go)) };
    }

    /// Targets (tagged, else current) and the entry the dialog starts from; None after showing why.
    fn attr_targets(&mut self) -> Option<(Endpoint, Vec<PathBuf>, u32)> {
        let p = &self.panels[self.active];
        let Some(ep) = p.loc.endpoint() else {
            self.read_only();
            return None;
        };
        let first = p.entries.iter().find(|e| p.tagged.contains(&e.os)).or(p.current()).filter(|e| !e.is_up())?;
        Some((ep, p.targets(), first.mode))
    }

    fn open_chmod(&mut self) {
        if let Some((ep, targets, mode)) = self.attr_targets() {
            self.mode = Mode::Form(Form::chmod(ep, targets, mode));
        }
    }

    fn open_chown(&mut self) {
        let Some((ep, targets, _)) = self.attr_targets() else { return };
        if !matches!(ep, Endpoint::Local) {
            // shortcut: SFTP v3 only has numeric ids and we can't map remote names; use the command line there
            return self.mode = Mode::Message("chown works on local files only (use the command line on remote hosts)".into());
        }
        match ops::owner_names(&targets[0]) {
            Ok((u, g)) => self.mode = Mode::Form(Form::chown(targets, u, g)),
            Err(e) => self.mode = Mode::Message(format!("{}: {e}", targets[0].display())),
        }
    }

    /// Links act on the current file. Default link name: same name in the other panel when it's on the
    /// same endpoint (mc), otherwise next to the file.
    fn open_link(&mut self, kind: LinkKind) {
        let p = &self.panels[self.active];
        let Some(ep) = p.loc.endpoint() else { return self.read_only() };
        if kind == LinkKind::Hard && !matches!(ep, Endpoint::Local) {
            return self.mode = Mode::Message("hard links work on local files only".into());
        }
        let Some(e) = p.current().filter(|e| !e.is_up()) else { return };
        let target = p.loc.child(&e.os);
        let other = &self.panels[self.active ^ 1].loc;
        let same = other.endpoint().is_some_and(|o| o.same(&ep));
        let dir = p.loc.path().to_path_buf();
        let name = if same { other.child(&e.os) } else { target.clone() };
        self.mode = Mode::Form(Form::link(ep, kind, dir, target.display().to_string(), name.display().to_string()));
    }

    fn submit_form(&mut self, fm: Form) {
        let mut errs = Vec::new();
        match &fm.kind {
            form::Kind::Chmod { ep, targets } => {
                let Some(mode) = fm.mode() else {
                    return self.mode = Mode::Message(format!("not an octal mode: {}", fm.field(0)));
                };
                for t in targets {
                    if let Err(e) = ep.chmod(t, mode) {
                        errs.push(format!("{}: {e}", t.display()));
                    }
                }
            }
            form::Kind::Chown { targets } => {
                let ids = ops::user_id(fm.field(0)).and_then(|u| Ok((u, ops::group_id(fm.field(1))?)));
                match ids {
                    Err(e) => errs.push(e),
                    Ok((u, g)) => targets.iter().for_each(|t| ops::chown_tree(t, u, g, fm.checked("Recursive"), &mut errs)),
                }
            }
            form::Kind::Link { ep, kind, dir } => {
                let (target, name) = (PathBuf::from(fm.field(0).trim()), fm.field(1).trim());
                let link = normalize(&dir.join(name)); // absolute names stay as they are
                let r = match kind {
                    LinkKind::Hard => fs::hard_link(normalize(&dir.join(&target)), &link),
                    LinkKind::Sym => ep.symlink(&target, &link),
                    LinkKind::RelSym => {
                        let abs = normalize(&dir.join(&target));
                        ep.symlink(&form::relative(&abs, link.parent().unwrap_or(Path::new("/"))), &link)
                    }
                };
                if let Err(e) = r {
                    errs.push(format!("{}: {e}", link.display()));
                }
            }
        }
        if !errs.is_empty() {
            let more = errs.len().saturating_sub(10);
            errs.truncate(10); // a recursive chown can fail on thousands of files
            if more > 0 {
                errs.push(format!("… and {more} more"));
            }
            self.mode = Mode::Message(errs.join("\n"));
        }
        self.reload_all();
    }

    /// Enter on the panel: dirs open, archives browse, executables run, other files go to xdg-open.
    fn open(&mut self, term: &mut DefaultTerminal) {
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

    fn run_command(&mut self, term: &mut DefaultTerminal) {
        let cmd = self.cmd.take();
        if self.history.last() != Some(&cmd) {
            self.history.push(cmd.clone());
        }
        self.hist = self.history.len();
        self.exec_line(term, cmd);
    }

    fn run_user_item(&mut self, i: usize, term: &mut DefaultTerminal) {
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
    fn resolve(&self, s: &str) -> PathBuf {
        let s = s.trim();
        let home = env::var("HOME").unwrap_or_default();
        let p = match s.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => PathBuf::from(format!("{home}{rest}")),
            _ => PathBuf::from(s),
        };
        normalize(&self.panels[self.active].loc.shell_dir().join(p))
    }

}

/// A remote or archived file copied to a temp dir by a job, ready for F3/F4.
struct Fetched {
    title: String, // of the job that fetched it
    tmp: TmpDir,
    local: PathBuf,
    upload: Option<(Endpoint, PathBuf, u32)>, // F4: where the edited file goes back, and its mode
}

/// Pager or editor for F3/F4: environment variable and fallback command.
fn viewer(edit: bool) -> (&'static str, &'static str) {
    // -c: paint from the top, else less bottom-aligns short files
    let pager = if preview::bat_available() { "bat --style=plain --paging=always --pager='less -Rc'" } else { "less -c" };
    if edit { ("EDITOR", "vi") } else { ("PAGER", pager) }
}

fn upload_title(ep: &Endpoint, file: &Path) -> String {
    let host = if let Endpoint::Sftp(h) = ep { h.label() } else { String::new() };
    format!("Upload {host}:{}", file.display())
}

fn not_uploaded(e: &std::io::Error, local: &Path) -> String {
    format!("upload failed: {e}\nThe remote file may be incomplete. Your edited copy is kept in\n{}", local.display())
}

/// Private (0700) temp dir, removed on drop. Each has its own name, so a kept one is never reused.
struct TmpDir(PathBuf);

impl TmpDir {
    fn new() -> std::io::Result<TmpDir> {
        use std::os::unix::fs::DirBuilderExt;
        for n in 0.. {
            let d = env::temp_dir().join(format!("xc-file-{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&d) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                r => return r.map(|()| TmpDir(d)),
            }
        }
        unreachable!()
    }

    /// Leave the dir on disk.
    fn keep(mut self) -> PathBuf {
        std::mem::take(&mut self.0)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn what(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("\"{}\"", one.file_name().unwrap_or_default().to_string_lossy()),
        v => format!("{} items", v.len()),
    }
}

fn fnum(c: char) -> u8 {
    if c == '0' { 10 } else { c as u8 - b'0' }
}

/// Shell-quote a name only when it needs it.
fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "._-+/@%:,=".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn normalize(p: &Path) -> PathBuf {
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
    fn tmp_dir_is_private_and_kept_on_request() {
        use std::os::unix::fs::PermissionsExt;
        let (a, b) = (TmpDir::new().unwrap(), TmpDir::new().unwrap());
        let (pa, pb) = (a.0.clone(), b.0.clone());
        assert_ne!(pa, pb);
        assert_eq!(fs::metadata(&pa).unwrap().permissions().mode() & 0o777, 0o700);
        drop(a);
        assert_eq!(b.keep(), pb);
        assert!(!pa.exists() && pb.exists());
        fs::remove_dir_all(pb).unwrap();
    }

    #[test]
    fn recent_connections() {
        let list = (0..20).map(|i| format!("h{i}")).collect();
        let list = push_recent(list, "h5".into());
        assert_eq!((list.len(), &list[0][..], &list[1][..], &list[19][..]), (20, "h5", "h0", "h19"));
        let list = push_recent(list, "new".into());
        assert_eq!((list.len(), &list[0][..], &list[19][..]), (20, "new", "h18"));
    }

    #[test]
    fn normalizing() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(normalize(Path::new("/..")), PathBuf::from("/"));
    }
}
