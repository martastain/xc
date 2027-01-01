//! The application: its state, the event loop and the results of background work.
mod actions;
mod fetch;
mod keys;
mod mouse;
mod nav;

use crate::archive::Index;
use crate::input::TextInput;
use crate::jobs::Jobs;
use crate::panel::{self, Loc, Panel};
use crate::sftp::Host;
use crate::state::{load_state, save_state};
use crate::{config, form, shell, ui};
pub(crate) use fetch::TmpDir;
use fetch::Fetched;
use notify::{EventKind, RecursiveMode, Watcher};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::text::Line;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use std::{env, fs};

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
    pub hits: Vec<(ratatui::layout::Rect, Hit)>, // click targets of the open dialog/menu, set by the UI
    drag_tag: Option<bool>,                       // right-drag in progress: mark (true) or unmark rows passed
    quit: bool,
}

pub fn run() -> std::io::Result<()> {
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
}
