//! What the dialogs start: copy, move, delete, pack, bulk rename, chmod, chown, links, dir sizes.
use super::fetch::TmpDir;
use super::nav::normalize;
use super::{Act, App, Mode};
use crate::form::{self, Form, LinkKind};
use crate::input::TextInput;
use crate::panel::{self, Loc};
use crate::vfs::Endpoint;
use crate::{archive, ops, shell};
use ratatui::DefaultTerminal;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

impl App {
    /// Ctrl-Space (mc): measure tagged dirs, else the dir under the cursor.
    pub(super) fn measure_dirs(&mut self) {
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

    pub(super) fn read_only(&mut self) {
        self.mode = Mode::Message("archive is read-only (F5 copies files out of it)".into());
    }

    pub(super) fn exec(&mut self, act: Act, text: String, term: &mut DefaultTerminal) {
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

    pub(super) fn start_pack(&mut self) {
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
    pub(super) fn transfer_dialog(&mut self, mv: bool, targets: Vec<PathBuf>, dir: Option<String>) {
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

    pub(super) fn shift_transfer(&mut self, mv: bool) {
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

    /// Oil-style rename: tagged files (else the whole dir) as lines in $EDITOR; saved lines = new names.
    pub(super) fn bulk_rename(&mut self, term: &mut DefaultTerminal) {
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

    pub(super) fn open_chmod(&mut self) {
        if let Some((ep, targets, mode)) = self.attr_targets() {
            self.mode = Mode::Form(Form::chmod(ep, targets, mode));
        }
    }

    pub(super) fn open_chown(&mut self) {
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
    pub(super) fn open_link(&mut self, kind: LinkKind) {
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

    pub(super) fn submit_form(&mut self, fm: Form) {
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
}

pub(super) fn what(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("\"{}\"", one.file_name().unwrap_or_default().to_string_lossy()),
        v => format!("{} items", v.len()),
    }
}
