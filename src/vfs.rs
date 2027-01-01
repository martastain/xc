//! One small filesystem interface for the copy/move/delete engine: local or an sftp session.
use crate::sftp::{Host, Session};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// A file being written. `finish` reports what only shows at the end: outstanding writes and the close, where
/// a server may say that it couldn't store the file. Dropping instead ignores those errors.
pub trait Out: Write {
    fn finish(self: Box<Self>) -> io::Result<()>;
}

impl Out for File {
    fn finish(self: Box<Self>) -> io::Result<()> {
        Ok(())
    }
}

/// Where files live; cheap to clone into job threads, which open their own `Vfs`.
#[derive(Clone)]
pub enum Endpoint {
    Local,
    Sftp(Arc<Host>),
}

impl Endpoint {
    pub fn open(&self) -> io::Result<Vfs> {
        Ok(match self {
            Endpoint::Local => Vfs::Local,
            Endpoint::Sftp(h) => Vfs::Sftp(h.session()?),
        })
    }
    pub fn same(&self, o: &Endpoint) -> bool {
        match (self, o) {
            (Endpoint::Local, Endpoint::Local) => true,
            (Endpoint::Sftp(a), Endpoint::Sftp(b)) => a.label() == b.label(),
            _ => false,
        }
    }
    /// Quick checks from the UI thread (sftp goes through the host's UI session).
    pub fn stat(&self, p: &Path, follow: bool) -> io::Result<Meta> {
        match self {
            Endpoint::Local => Vfs::Local.stat(p, follow),
            Endpoint::Sftp(h) => h.with_ui(|s| if follow { s.stat(p) } else { s.lstat(p) }).map(Meta::from),
        }
    }
    /// Like `stat`, but None only if `p` really doesn't exist: a dead connection is an error, not "nothing there".
    pub fn lookup(&self, p: &Path, follow: bool) -> io::Result<Option<Meta>> {
        match self.stat(p, follow) {
            Ok(m) => Ok(Some(m)),
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn mkdir(&self, p: &Path) -> io::Result<()> {
        match self {
            Endpoint::Local => fs::create_dir_all(p),
            Endpoint::Sftp(h) => h.with_ui(|s| s.mkdir(p, 0o755)),
        }
    }
    pub fn chmod(&self, p: &Path, mode: u32) -> io::Result<()> {
        match self {
            Endpoint::Local => fs::set_permissions(p, fs::Permissions::from_mode(mode)),
            Endpoint::Sftp(h) => h.with_ui(|s| s.chmod(p, mode)),
        }
    }
    pub fn symlink(&self, target: &Path, link: &Path) -> io::Result<()> {
        match self {
            Endpoint::Local => std::os::unix::fs::symlink(target, link),
            Endpoint::Sftp(h) => h.with_ui(|s| s.symlink(target, link)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Meta {
    pub is_dir: bool,
    pub is_link: bool,
    pub special: bool, // pipe, socket or device: opening one can block forever
    pub size: u64,
    pub mode: u32,
    pub mtime: SystemTime,
}

impl From<crate::sftp::Attrs> for Meta {
    fn from(a: crate::sftp::Attrs) -> Meta {
        Meta { is_dir: a.is_dir(), is_link: a.is_link(), special: a.is_special(), size: a.size.unwrap_or(0), mode: a.mode(), mtime: a.mtime() }
    }
}

impl From<fs::Metadata> for Meta {
    fn from(m: fs::Metadata) -> Meta {
        Meta {
            is_dir: m.is_dir(),
            is_link: m.file_type().is_symlink(),
            special: !(m.is_file() || m.is_dir() || m.file_type().is_symlink()),
            size: m.len(),
            mode: m.permissions().mode() & 0o7777,
            mtime: m.modified().unwrap_or(UNIX_EPOCH),
        }
    }
}

pub enum Vfs {
    Local,
    Sftp(Session),
}

impl Vfs {
    pub fn stat(&mut self, p: &Path, follow: bool) -> io::Result<Meta> {
        match self {
            Vfs::Local => (if follow { fs::metadata(p) } else { fs::symlink_metadata(p) }).map(Meta::from),
            Vfs::Sftp(s) => (if follow { s.stat(p) } else { s.lstat(p) }).map(Meta::from),
        }
    }
    pub fn exists(&mut self, p: &Path) -> bool {
        self.stat(p, false).is_ok()
    }
    pub fn read_dir(&mut self, p: &Path) -> io::Result<Vec<(OsString, Meta)>> {
        match self {
            Vfs::Local => fs::read_dir(p)?.map(|e| e.and_then(|e| Ok((e.file_name(), e.metadata()?.into())))).collect(),
            Vfs::Sftp(s) => Ok(s.read_dir(p)?.into_iter().map(|(n, a)| (n, a.into())).collect()),
        }
    }
    /// Make sure `p` is a directory (parents must exist, except locally).
    pub fn ensure_dir(&mut self, p: &Path, mode: u32) -> io::Result<()> {
        if self.stat(p, true).is_ok_and(|m| m.is_dir) {
            return Ok(());
        }
        match self {
            Vfs::Local => fs::create_dir_all(p),
            Vfs::Sftp(s) => s.mkdir(p, mode),
        }
    }
    pub fn open_read(&mut self, p: &Path) -> io::Result<Box<dyn Read + '_>> {
        Ok(match self {
            Vfs::Local => Box::new(File::open(p)?),
            Vfs::Sftp(s) => Box::new(s.reader(p)?),
        })
    }
    /// Truncating create. Call `finish()` when done.
    pub fn create(&mut self, p: &Path, mode: u32) -> io::Result<Box<dyn Out + '_>> {
        Ok(match self {
            Vfs::Local => Box::new(File::create(p)?),
            Vfs::Sftp(s) => Box::new(s.writer(p, mode)?),
        })
    }
    pub fn read_link(&mut self, p: &Path) -> io::Result<PathBuf> {
        match self {
            Vfs::Local => fs::read_link(p),
            Vfs::Sftp(s) => s.read_link(p),
        }
    }
    pub fn symlink(&mut self, target: &Path, link: &Path) -> io::Result<()> {
        match self {
            Vfs::Local => symlink(target, link),
            Vfs::Sftp(s) => s.symlink(target, link),
        }
    }
    pub fn remove_file(&mut self, p: &Path) -> io::Result<()> {
        match self {
            Vfs::Local => fs::remove_file(p),
            Vfs::Sftp(s) => s.remove(p),
        }
    }
    pub fn remove_dir(&mut self, p: &Path) -> io::Result<()> {
        match self {
            Vfs::Local => fs::remove_dir(p),
            Vfs::Sftp(s) => s.rmdir(p),
        }
    }
    pub fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        match self {
            Vfs::Local => fs::rename(from, to),
            Vfs::Sftp(s) => s.rename(from, to),
        }
    }
    /// `p` with symlinks resolved.
    pub fn real(&mut self, p: &Path) -> io::Result<PathBuf> {
        match self {
            Vfs::Local => fs::canonicalize(p),
            Vfs::Sftp(s) => s.realpath(p),
        }
    }
    /// Would writing to `d` hit `s` itself? Also when the paths differ: symlinks and, locally, hard links
    /// and bind mounts.
    pub fn same_file(&mut self, s: &Path, d: &Path) -> bool {
        // (the entry itself, what it points to)
        fn same<T: PartialEq>(s: (Option<T>, Option<T>), d: (Option<T>, Option<T>)) -> bool {
            (s.0.is_some() && (s.0 == d.0 || s.0 == d.1)) || (s.1.is_some() && s.1 == d.0)
        }
        match self {
            Vfs::Local => {
                let id = |m: io::Result<fs::Metadata>| m.ok().map(|m| (m.dev(), m.ino()));
                let ids = |p: &Path| (id(fs::symlink_metadata(p)), id(fs::metadata(p)));
                same(ids(s), ids(d))
            }
            Vfs::Sftp(v) => {
                let mut ids = |p: &Path| {
                    let dir = p.parent().and_then(|d| v.realpath(d).ok());
                    (dir.zip(p.file_name()).map(|(d, n)| d.join(n)), v.realpath(p).ok())
                };
                same(ids(s), ids(d))
            }
        }
    }
    /// Is `d` (which may not exist yet) the directory `s` or somewhere below it, symlinks resolved?
    pub fn inside(&mut self, s: &Path, d: &Path) -> bool {
        if !self.stat(s, false).is_ok_and(|m| m.is_dir) {
            return false;
        }
        let (Ok(rs), Some(rd)) = (self.real(s), d.ancestors().find_map(|a| self.real(a).ok())) else { return false };
        // same_file: bind mounts
        rd.starts_with(&rs) || (matches!(self, Vfs::Local) && rd.ancestors().any(|a| self.same_file(&rs, a)))
    }
    /// Give `new` the owner of `old`, if we may. Local only: SFTP hides who may.
    pub fn keep_owner(&mut self, old: &Path, new: &Path) {
        if let Vfs::Local = self
            && let Ok(m) = fs::metadata(old)
        {
            let _ = std::os::unix::fs::chown(new, Some(m.uid()), Some(m.gid()));
        }
    }
    /// Put the finished `tmp` in place of `to`. On error `tmp` is gone, unless it's the only copy left.
    pub fn replace(&mut self, tmp: &Path, to: &Path) -> io::Result<()> {
        let Err(e) = self.rename(tmp, to) else { return Ok(()) };
        // plain SFTP v3 rename refuses an existing target
        let r = if matches!(self, Vfs::Sftp(s) if !s.posix_rename) { self.remove_file(to) } else { Err(e) };
        if let Err(e) = r {
            let _ = self.remove_file(tmp);
            return Err(e);
        }
        self.rename(tmp, to).map_err(|e| io::Error::other(format!("{e}; the new file is complete, but left as {}", tmp.display())))
    }
    pub fn set_meta(&mut self, p: &Path, mode: u32, mtime: SystemTime) -> io::Result<()> {
        match self {
            Vfs::Local => {
                fs::set_permissions(p, fs::Permissions::from_mode(mode))?;
                // futimens needs ownership, not a writable fd, so read-only files work too
                File::open(p)?.set_modified(mtime)
            }
            Vfs::Sftp(s) => s.set_meta(p, mode, mtime),
        }
    }
}
