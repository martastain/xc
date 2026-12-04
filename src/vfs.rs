//! One small filesystem interface for the copy/move/delete engine: local or an sftp session.
use crate::sftp::{Host, Session};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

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
    pub size: u64,
    pub mode: u32,
    pub mtime: SystemTime,
}

impl From<crate::sftp::Attrs> for Meta {
    fn from(a: crate::sftp::Attrs) -> Meta {
        Meta { is_dir: a.is_dir(), is_link: a.is_link(), size: a.size.unwrap_or(0), mode: a.mode(), mtime: a.mtime() }
    }
}

impl From<fs::Metadata> for Meta {
    fn from(m: fs::Metadata) -> Meta {
        Meta {
            is_dir: m.is_dir(),
            is_link: m.file_type().is_symlink(),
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
    /// Truncating create. Call `flush()` when done: for sftp that's where write errors surface.
    pub fn create(&mut self, p: &Path, mode: u32) -> io::Result<Box<dyn Write + '_>> {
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
