use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use crate::archive::Index;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SortKey {
    Name,
    Ext,
    Mtime,
    Size,
}

pub struct Entry {
    pub name: String, // display (lossy) name
    pub os: OsString, // real name, used for every fs operation
    pub is_dir: bool, // also true for a symlink pointing to a dir
    pub is_link: bool,
    pub size: u64,
    pub mtime: SystemTime,
    pub mode: u32,
}

impl Entry {
    pub fn is_up(&self) -> bool {
        self.name == ".."
    }
    pub fn is_exec(&self) -> bool {
        !self.is_dir && self.mode & 0o111 != 0
    }
}

/// Where a panel is. M3 adds Sftp.
#[derive(Clone)]
pub enum Loc {
    Local(PathBuf),
    Archive(Arc<Index>, PathBuf), // inner path, "" = archive root
}

impl PartialEq for Loc {
    fn eq(&self, o: &Loc) -> bool {
        match (self, o) {
            (Loc::Local(a), Loc::Local(b)) => a == b,
            (Loc::Archive(a, x), Loc::Archive(b, y)) => Arc::ptr_eq(a, b) && x == y,
            _ => false,
        }
    }
}

impl Loc {
    /// Local dir for commands, Ctrl-O and the watcher.
    pub fn shell_dir(&self) -> PathBuf {
        match self {
            Loc::Local(p) => p.clone(),
            Loc::Archive(ix, _) => ix.path.parent().unwrap_or(Path::new("/")).to_path_buf(),
        }
    }
    pub fn title(&self) -> String {
        match self {
            Loc::Local(p) => crate::ui::tilde(p),
            Loc::Archive(ix, inner) if inner.as_os_str().is_empty() => crate::ui::tilde(&ix.path),
            Loc::Archive(ix, inner) => crate::ui::tilde(&ix.path.join(inner)),
        }
    }
    pub fn is_archive(&self) -> bool {
        matches!(self, Loc::Archive(..))
    }
    /// Full path of a child: absolute for local, inner path for archives.
    pub fn child(&self, name: &OsString) -> PathBuf {
        match self {
            Loc::Local(p) => p.join(name),
            Loc::Archive(_, inner) => inner.join(name),
        }
    }
}

pub struct Panel {
    pub loc: Loc,
    pub prev: Option<Loc>,
    pub entries: Vec<Entry>,
    pub cursor: usize,
    pub offset: usize,
    pub height: usize, // visible rows, set by the UI on each draw
    pub tagged: HashSet<OsString>,
    pub sort: SortKey,
    pub reverse: bool,
    pub show_hidden: bool,
    pub search: Option<String>,
}

impl Panel {
    pub fn new(dir: PathBuf) -> Self {
        let mut p = Panel {
            loc: Loc::Local(PathBuf::new()),
            prev: None,
            entries: Vec::new(),
            cursor: 0,
            offset: 0,
            height: 10,
            tagged: HashSet::new(),
            sort: SortKey::Name,
            reverse: false,
            show_hidden: true,
            search: None,
        };
        if p.cd(Loc::Local(dir)).is_err() {
            let _ = p.cd(Loc::Local("/".into()));
        }
        p
    }

    /// Listing of a local dir without becoming a panel (quick view).
    pub fn peek(dir: &Path) -> io::Result<Vec<Entry>> {
        list(&Loc::Local(dir.to_path_buf()), true)
    }

    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    /// Change directory; on error the panel stays where it was.
    pub fn cd(&mut self, loc: Loc) -> io::Result<()> {
        let entries = list(&loc, self.show_hidden)?;
        if self.loc != loc {
            self.prev = Some(std::mem::replace(&mut self.loc, loc));
        }
        self.entries = entries;
        self.tagged.clear();
        self.cursor = 0;
        self.offset = 0;
        self.search = None;
        self.sort_entries();
        Ok(())
    }

    /// Re-read the current dir, keeping cursor (by name) and tags.
    pub fn reload(&mut self) {
        let keep = self.current().map(|e| e.os.clone());
        match list(&self.loc, self.show_hidden) {
            Ok(e) => self.entries = e,
            Err(_) => {
                // dir (or archive) vanished: climb up until something is readable
                let mut d = self.loc.shell_dir();
                while !d.is_dir() && d.pop() {}
                let _ = self.cd(Loc::Local(d));
                return;
            }
        }
        self.sort_entries();
        let names: HashSet<&OsString> = self.entries.iter().map(|e| &e.os).collect();
        self.tagged.retain(|n| names.contains(n));
        match keep {
            Some(n) => self.select(&n),
            None => self.cursor = 0,
        }
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
    }

    pub fn select(&mut self, name: &OsString) {
        if let Some(i) = self.entries.iter().position(|e| &e.os == name) {
            self.cursor = i;
        }
    }

    pub fn set_sort(&mut self, key: SortKey) {
        if self.sort == key {
            self.reverse = !self.reverse;
        } else {
            self.sort = key;
            self.reverse = false;
        }
        let keep = self.current().map(|e| e.os.clone());
        self.sort_entries();
        if let Some(n) = keep {
            self.select(&n);
        }
    }

    fn sort_entries(&mut self) {
        let up = self.entries.iter().position(|e| e.is_up()).map(|i| self.entries.remove(i));
        let (key, rev) = (self.sort, self.reverse);
        self.entries.sort_by(|a, b| {
            let by_name = || a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name));
            let o = match key {
                SortKey::Name => by_name(),
                SortKey::Ext => ext(&a.name).cmp(&ext(&b.name)).then_with(by_name),
                SortKey::Mtime => b.mtime.cmp(&a.mtime).then_with(by_name),
                SortKey::Size => b.size.cmp(&a.size).then_with(by_name),
            };
            b.is_dir.cmp(&a.is_dir).then(if rev { o.reverse() } else { o })
        });
        if let Some(up) = up {
            self.entries.insert(0, up);
        }
    }

    pub fn move_by(&mut self, d: isize) {
        let max = self.entries.len().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + d).clamp(0, max) as usize;
    }

    pub fn enter(&mut self) -> io::Result<()> {
        let Some(e) = self.current() else { return Ok(()) };
        if e.is_up() {
            return self.go_parent();
        }
        if e.is_dir {
            let child = self.loc.child(&e.os);
            let loc = match &self.loc {
                Loc::Local(_) => Loc::Local(child),
                Loc::Archive(ix, _) => Loc::Archive(ix.clone(), child),
            };
            return self.cd(loc);
        }
        Ok(())
    }

    pub fn go_parent(&mut self) -> io::Result<()> {
        let (parent, from) = match &self.loc {
            Loc::Local(d) => match d.parent() {
                Some(p) => (Loc::Local(p.to_path_buf()), d.file_name()),
                None => return Ok(()),
            },
            Loc::Archive(ix, inner) if inner.as_os_str().is_empty() => {
                (Loc::Local(ix.path.parent().unwrap_or(Path::new("/")).to_path_buf()), ix.path.file_name())
            }
            Loc::Archive(ix, inner) => (Loc::Archive(ix.clone(), inner.parent().unwrap_or(Path::new("")).to_path_buf()), inner.file_name()),
        };
        let from = from.map(|n| n.to_os_string());
        self.cd(parent)?;
        if let Some(n) = from {
            self.select(&n);
        }
        Ok(())
    }

    /// Tagged entries, or the one under the cursor.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.tagged.is_empty() {
            return self.current().filter(|e| !e.is_up()).map(|e| vec![self.loc.child(&e.os)]).unwrap_or_default();
        }
        self.entries.iter().filter(|e| self.tagged.contains(&e.os)).map(|e| self.loc.child(&e.os)).collect()
    }

    pub fn toggle_tag(&mut self) {
        if let Some(e) = self.current().filter(|e| !e.is_up()) {
            let n = e.os.clone();
            if !self.tagged.remove(&n) {
                self.tagged.insert(n);
            }
        }
        self.move_by(1);
    }

    /// mc semantics: patterns and inversion touch files only, not dirs.
    pub fn tag_glob(&mut self, pat: &str, on: bool) {
        for e in self.entries.iter().filter(|e| !e.is_dir && glob(pat.as_bytes(), e.name.as_bytes())) {
            if on {
                self.tagged.insert(e.os.clone());
            } else {
                self.tagged.remove(&e.os);
            }
        }
    }

    pub fn invert_tags(&mut self) {
        for e in self.entries.iter().filter(|e| !e.is_dir) {
            if !self.tagged.remove(&e.os) {
                self.tagged.insert(e.os.clone());
            }
        }
    }

    /// Quick search: jump to the first name starting with `s`, beginning at `from`, wrapping.
    pub fn search_from(&mut self, s: &str, from: usize) -> bool {
        let s = s.to_lowercase();
        let n = self.entries.len();
        for i in 0..n {
            let j = (from + i) % n;
            if self.entries[j].name.to_lowercase().starts_with(&s) {
                self.cursor = j;
                return true;
            }
        }
        false
    }

    pub fn tagged_size(&self) -> u64 {
        self.entries.iter().filter(|e| self.tagged.contains(&e.os)).map(|e| e.size).sum()
    }
}

fn up() -> Entry {
    Entry { name: "..".into(), os: "..".into(), is_dir: true, is_link: false, size: 0, mtime: UNIX_EPOCH, mode: 0 }
}

fn list(loc: &Loc, hidden: bool) -> io::Result<Vec<Entry>> {
    let dir = match loc {
        Loc::Local(d) => d,
        Loc::Archive(ix, inner) => {
            let mut v = vec![up()];
            v.extend(ix.list(inner).into_iter().filter(|e| hidden || !e.name.starts_with('.')));
            return Ok(v);
        }
    };
    let mut v = Vec::new();
    if dir.parent().is_some() {
        v.push(up());
    }
    for de in fs::read_dir(dir)? {
        let Ok(de) = de else { continue };
        let os = de.file_name();
        let name = os.to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let Ok(lmeta) = de.metadata() else { continue }; // does not follow symlinks
        let is_link = lmeta.file_type().is_symlink();
        let meta = if is_link { fs::metadata(de.path()).unwrap_or(lmeta) } else { lmeta };
        v.push(Entry {
            name,
            os,
            is_dir: meta.is_dir(),
            is_link,
            size: meta.len(),
            mtime: meta.modified().unwrap_or(UNIX_EPOCH),
            mode: meta.permissions().mode(),
        });
    }
    Ok(v)
}

fn ext(name: &str) -> String {
    name.rfind('.').filter(|&i| i > 0).map(|i| name[i + 1..].to_lowercase()).unwrap_or_default()
}

/// `*` and `?` wildcards, case-sensitive like mc.
/// shortcut: `?` matches one byte, not one char; fine for ASCII names, upgrade if it bites.
pub fn glob(p: &[u8], s: &[u8]) -> bool {
    match (p.first(), s.first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&p[1..], s) || (!s.is_empty() && glob(p, &s[1..])),
        (Some(b'?'), Some(_)) => glob(&p[1..], &s[1..]),
        (Some(a), Some(b)) if a == b => glob(&p[1..], &s[1..]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_works() {
        assert!(glob(b"*", b"anything"));
        assert!(glob(b"*.rs", b"main.rs"));
        assert!(!glob(b"*.rs", b"main.rsx"));
        assert!(glob(b"a?c*", b"abcdef"));
        assert!(!glob(b"a?c", b"ac"));
        assert!(glob(b"*a*b*", b"xxaxxbxx"));
    }

    #[test]
    fn ext_ignores_dotfiles() {
        assert_eq!(ext(".bashrc"), "");
        assert_eq!(ext("a.TAR.GZ"), "gz");
        assert_eq!(ext("noext"), "");
    }
}
