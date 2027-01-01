//! SFTP v3 packets: numbers, encoding, decoding. Replies come from a server we don't trust: every read is checked.
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const INIT: u8 = 1;
pub(super) const VERSION: u8 = 2;
pub(super) const OPEN: u8 = 3;
pub(super) const CLOSE: u8 = 4;
pub(super) const READ: u8 = 5;
pub(super) const WRITE: u8 = 6;
pub(super) const LSTAT: u8 = 7;
pub(super) const SETSTAT: u8 = 9;
pub(super) const OPENDIR: u8 = 11;
pub(super) const READDIR: u8 = 12;
pub(super) const REMOVE: u8 = 13;
pub(super) const MKDIR: u8 = 14;
pub(super) const RMDIR: u8 = 15;
pub(super) const REALPATH: u8 = 16;
pub(super) const STAT: u8 = 17;
pub(super) const RENAME: u8 = 18;
pub(super) const READLINK: u8 = 19;
pub(super) const SYMLINK: u8 = 20;
pub(super) const EXTENDED: u8 = 200;
pub(super) const STATUS: u8 = 101;
pub(super) const HANDLE: u8 = 102;
pub(super) const DATA: u8 = 103;
pub(super) const NAME: u8 = 104;
pub(super) const ATTRS: u8 = 105;

pub(super) const F_READ: u32 = 1;
pub(super) const F_WRITE: u32 = 2;
pub(super) const F_CREAT: u32 = 8;
pub(super) const F_TRUNC: u32 = 0x10;

#[derive(Clone, Copy, Default, Debug)]
pub struct Attrs {
    pub size: Option<u64>,
    pub perm: Option<u32>, // includes file type bits
    pub atime: Option<u32>,
    pub mtime: Option<u32>,
}

impl Attrs {
    pub fn is_dir(&self) -> bool {
        self.perm.is_some_and(|p| p & 0o170000 == 0o040000)
    }
    pub fn is_link(&self) -> bool {
        self.perm.is_some_and(|p| p & 0o170000 == 0o120000)
    }
    /// Pipe, socket or device. Servers that send no type bits get the benefit of the doubt.
    pub fn is_special(&self) -> bool {
        self.perm.is_some_and(|p| !matches!(p & 0o170000, 0 | 0o040000 | 0o100000 | 0o120000))
    }
    pub fn mode(&self) -> u32 {
        self.perm.unwrap_or(0o644) & 0o7777
    }
    pub fn mtime(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.mtime.unwrap_or(0) as u64)
    }
}

pub(super) fn put_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_be_bytes());
}
pub(super) fn put_u64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_be_bytes());
}
pub(super) fn put_str(b: &mut Vec<u8>, s: &[u8]) {
    put_u32(b, s.len() as u32);
    b.extend_from_slice(s);
}
pub(super) fn put_path(b: &mut Vec<u8>, p: &Path) {
    put_str(b, p.as_os_str().as_bytes());
}
pub(super) fn put_attrs(b: &mut Vec<u8>, a: &Attrs) {
    let mut flags = 0;
    if a.size.is_some() {
        flags |= 1;
    }
    if a.perm.is_some() {
        flags |= 4;
    }
    if a.mtime.is_some() {
        flags |= 8;
    }
    put_u32(b, flags);
    if let Some(s) = a.size {
        put_u64(b, s);
    }
    if let Some(p) = a.perm {
        put_u32(b, p);
    }
    if let Some(m) = a.mtime {
        put_u32(b, a.atime.unwrap_or(m));
        put_u32(b, m);
    }
}

pub(super) fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed sftp packet")
}

pub(super) struct Cur<'a>(pub(super) &'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    pub(super) fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub(super) fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub(super) fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    pub(super) fn attrs(&mut self) -> io::Result<Attrs> {
        let flags = self.u32()?;
        let mut a = Attrs::default();
        if flags & 1 != 0 {
            a.size = Some(self.u64()?);
        }
        if flags & 2 != 0 {
            self.u32()?; // uid
            self.u32()?; // gid
        }
        if flags & 4 != 0 {
            a.perm = Some(self.u32()?);
        }
        if flags & 8 != 0 {
            a.atime = Some(self.u32()?);
            a.mtime = Some(self.u32()?);
        }
        if flags & 0x8000_0000 != 0 {
            for _ in 0..self.u32()? {
                self.bytes()?;
                self.bytes()?;
            }
        }
        Ok(a)
    }
}

/// STATUS packet → Ok or a matching io::Error. Code 1 (EOF) becomes UnexpectedEof.
pub(super) fn status(ty: u8, body: &[u8]) -> io::Result<()> {
    if ty != STATUS {
        return Err(bad());
    }
    let mut c = Cur(body);
    let code = c.u32()?;
    let msg = c.bytes().map(|m| String::from_utf8_lossy(m).into_owned()).unwrap_or_default();
    use io::ErrorKind::*;
    match code {
        0 => Ok(()),
        1 => Err(io::Error::new(UnexpectedEof, "end of file")),
        2 => Err(io::Error::new(NotFound, if msg.is_empty() { "no such file".into() } else { msg })),
        3 => Err(io::Error::new(PermissionDenied, if msg.is_empty() { "permission denied".into() } else { msg })),
        6 | 7 => Err(io::Error::new(ConnectionAborted, "connection lost")),
        _ => Err(io::Error::other(if msg.is_empty() { format!("sftp error {code}") } else { msg })),
    }
}
