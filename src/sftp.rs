//! Minimal SFTP v3 client over `ssh -s <host> sftp` (or any process speaking SFTP on stdio).
//! One authenticated ssh ControlMaster per host; every Session is a cheap multiplexed channel.
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const SETSTAT: u8 = 9;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const READLINK: u8 = 19;
const SYMLINK: u8 = 20;
const EXTENDED: u8 = 200;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRS: u8 = 105;

const F_READ: u32 = 1;
const F_WRITE: u32 = 2;
const F_CREAT: u32 = 8;
const F_TRUNC: u32 = 0x10;

const CHUNK: u32 = 32 * 1024;
const WINDOW: usize = 64; // requests in flight: 2 MiB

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

fn put_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_be_bytes());
}
fn put_u64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_be_bytes());
}
fn put_str(b: &mut Vec<u8>, s: &[u8]) {
    put_u32(b, s.len() as u32);
    b.extend_from_slice(s);
}
fn put_path(b: &mut Vec<u8>, p: &Path) {
    put_str(b, p.as_os_str().as_bytes());
}
fn put_attrs(b: &mut Vec<u8>, a: &Attrs) {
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

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed sftp packet")
}

struct Cur<'a>(&'a [u8]);

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn attrs(&mut self) -> io::Result<Attrs> {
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
fn status(ty: u8, body: &[u8]) -> io::Result<()> {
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

pub struct Session {
    child: Child,
    w: BufWriter<ChildStdin>,
    r: BufReader<ChildStdout>,
    next: u32,
    stash: HashMap<u32, (u8, Vec<u8>)>, // responses that arrived for other request ids
    pub posix_rename: bool,
    dead: bool, // a reply timed out: the stream is out of step, refuse further use
    timeout: Duration,
}

/// No reply for this long = the link is stuck (seen: rclone's TLS connection stalled after a network blip).
/// Long enough for rclone to list a big bucket dir, which it does before answering the first READDIR.
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Session {
    pub fn spawn(mut cmd: Command) -> io::Result<Session> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let w = BufWriter::new(child.stdin.take().ok_or_else(bad)?);
        let r = BufReader::new(child.stdout.take().ok_or_else(bad)?);
        let mut s = Session { child, w, r, next: 1, stash: HashMap::new(), posix_rename: false, dead: false, timeout: REPLY_TIMEOUT };
        let mut b = Vec::new();
        put_u32(&mut b, 5);
        b.push(INIT);
        put_u32(&mut b, 3);
        s.w.write_all(&b)?;
        s.w.flush()?;
        let (ty, body) = s.read_packet()?;
        if ty != VERSION {
            return Err(bad());
        }
        let mut c = Cur(&body);
        c.u32()?;
        while !c.0.is_empty() {
            let (name, _data) = (c.bytes()?, c.bytes()?);
            s.posix_rename |= name == b"posix-rename@openssh.com";
        }
        Ok(s)
    }

    fn read_packet(&mut self) -> io::Result<(u8, Vec<u8>)> {
        if self.dead {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connection timed out"));
        }
        if self.r.buffer().is_empty() {
            use std::os::fd::AsRawFd;
            let mut pfd = libc::pollfd { fd: self.r.get_ref().as_raw_fd(), events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd for the duration of the call
            if unsafe { libc::poll(&mut pfd, 1, self.timeout.as_millis() as i32) } == 0 {
                self.dead = true;
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no reply in 60 s (connection stuck?)"));
            }
        }
        let mut len = [0; 4];
        self.r.read_exact(&mut len).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof { io::Error::new(io::ErrorKind::ConnectionAborted, "connection closed") } else { e }
        })?;
        let n = u32::from_be_bytes(len) as usize;
        if n == 0 || n > 1 << 24 {
            return Err(bad());
        }
        let mut body = vec![0; n];
        self.r.read_exact(&mut body)?;
        let ty = body.remove(0);
        Ok((ty, body))
    }

    fn send(&mut self, ty: u8, body: &[u8]) -> io::Result<u32> {
        if self.dead {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "connection timed out"));
        }
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        let mut h = Vec::with_capacity(9);
        put_u32(&mut h, 5 + body.len() as u32);
        h.push(ty);
        put_u32(&mut h, id);
        self.w.write_all(&h)?;
        self.w.write_all(body)?;
        Ok(id)
    }

    fn wait(&mut self, id: u32) -> io::Result<(u8, Vec<u8>)> {
        self.w.flush()?;
        if let Some(r) = self.stash.remove(&id) {
            return Ok(r);
        }
        loop {
            let (ty, body) = self.read_packet()?;
            let rid = Cur(&body).u32()?;
            let rest = body[4..].to_vec();
            if rid == id {
                return Ok((ty, rest));
            }
            self.stash.insert(rid, (ty, rest));
        }
    }

    fn call(&mut self, ty: u8, body: &[u8]) -> io::Result<(u8, Vec<u8>)> {
        let id = self.send(ty, body)?;
        self.wait(id)
    }

    fn call_status(&mut self, ty: u8, body: &[u8]) -> io::Result<()> {
        let (t, b) = self.call(ty, body)?;
        status(t, &b)
    }

    fn call_path(&mut self, ty: u8, p: &Path) -> io::Result<(u8, Vec<u8>)> {
        let mut b = Vec::new();
        put_path(&mut b, p);
        self.call(ty, &b)
    }

    fn first_name(t: u8, b: &[u8]) -> io::Result<PathBuf> {
        if t != NAME {
            status(t, b)?;
            return Err(bad());
        }
        let mut c = Cur(b);
        if c.u32()? == 0 {
            return Err(bad());
        }
        Ok(PathBuf::from(OsString::from_vec(c.bytes()?.to_vec())))
    }

    pub fn realpath(&mut self, p: &Path) -> io::Result<PathBuf> {
        let (t, b) = self.call_path(REALPATH, p)?;
        Self::first_name(t, &b)
    }

    pub fn read_link(&mut self, p: &Path) -> io::Result<PathBuf> {
        let (t, b) = self.call_path(READLINK, p)?;
        Self::first_name(t, &b)
    }

    fn attrs_of(&mut self, ty: u8, p: &Path) -> io::Result<Attrs> {
        let (t, b) = self.call_path(ty, p)?;
        if t != ATTRS {
            status(t, &b)?;
            return Err(bad());
        }
        Cur(&b).attrs()
    }
    pub fn stat(&mut self, p: &Path) -> io::Result<Attrs> {
        self.attrs_of(STAT, p)
    }
    pub fn lstat(&mut self, p: &Path) -> io::Result<Attrs> {
        self.attrs_of(LSTAT, p)
    }

    fn handle(t: u8, b: &[u8]) -> io::Result<Vec<u8>> {
        if t != HANDLE {
            status(t, b)?;
            return Err(bad());
        }
        Ok(Cur(b).bytes()?.to_vec())
    }

    fn close(&mut self, h: &[u8]) -> io::Result<()> {
        let mut b = Vec::new();
        put_str(&mut b, h);
        self.call_status(CLOSE, &b)
    }

    /// Entries without `.` and `..`, each name once. Names end up in local paths and the server may be hostile,
    /// so one that isn't a plain file name fails the listing. Attrs are lstat-style (symlinks not followed).
    pub fn read_dir(&mut self, p: &Path) -> io::Result<Vec<(OsString, Attrs)>> {
        let (t, b) = self.call_path(OPENDIR, p)?;
        let h = Self::handle(t, &b)?;
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut hb = Vec::new();
        put_str(&mut hb, &h);
        let res = loop {
            let (t, b) = match self.call(READDIR, &hb) {
                Ok(r) => r,
                Err(e) => break Err(e),
            };
            if t != NAME {
                match status(t, &b) {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break Ok(()),
                    Err(e) => break Err(e),
                    Ok(()) => break Err(bad()),
                }
            }
            let mut c = Cur(&b);
            let parsed = (|| {
                for _ in 0..c.u32()? {
                    let name = c.bytes()?.to_vec();
                    c.bytes()?; // longname
                    let a = c.attrs()?;
                    if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("unsafe file name from the server: {:?}", String::from_utf8_lossy(&name))));
                    }
                    if name != b"." && name != b".." && seen.insert(name.clone()) {
                        out.push((OsString::from_vec(name), a));
                    }
                }
                Ok(())
            })();
            if let Err(e) = parsed {
                break Err(e);
            }
        };
        let _ = self.close(&h);
        res.map(|_| out)
    }

    pub fn mkdir(&mut self, p: &Path, mode: u32) -> io::Result<()> {
        let mut b = Vec::new();
        put_path(&mut b, p);
        put_attrs(&mut b, &Attrs { perm: Some(mode), ..Default::default() });
        self.call_status(MKDIR, &b)
    }

    pub fn rmdir(&mut self, p: &Path) -> io::Result<()> {
        let (t, b) = self.call_path(RMDIR, p)?;
        status(t, &b)
    }

    pub fn remove(&mut self, p: &Path) -> io::Result<()> {
        let (t, b) = self.call_path(REMOVE, p)?;
        status(t, &b)
    }

    /// Overwrites an existing target when the server supports posix-rename (OpenSSH does).
    pub fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let mut b = Vec::new();
        if self.posix_rename {
            put_str(&mut b, b"posix-rename@openssh.com");
        }
        put_path(&mut b, from);
        put_path(&mut b, to);
        self.call_status(if self.posix_rename { EXTENDED } else { RENAME }, &b)
    }

    /// OpenSSH takes (target, link), reversed from the draft spec.
    pub fn symlink(&mut self, target: &Path, link: &Path) -> io::Result<()> {
        let mut b = Vec::new();
        put_path(&mut b, target);
        put_path(&mut b, link);
        self.call_status(SYMLINK, &b)
    }

    pub fn set_meta(&mut self, p: &Path, mode: u32, mtime: SystemTime) -> io::Result<()> {
        let secs = mtime.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let mut b = Vec::new();
        put_path(&mut b, p);
        put_attrs(&mut b, &Attrs { perm: Some(mode), mtime: Some(secs), ..Default::default() });
        self.call_status(SETSTAT, &b)
    }

    pub fn chmod(&mut self, p: &Path, mode: u32) -> io::Result<()> {
        let mut b = Vec::new();
        put_path(&mut b, p);
        put_attrs(&mut b, &Attrs { perm: Some(mode), ..Default::default() });
        self.call_status(SETSTAT, &b)
    }

    fn open(&mut self, p: &Path, flags: u32, mode: u32) -> io::Result<Vec<u8>> {
        let mut b = Vec::new();
        put_path(&mut b, p);
        put_u32(&mut b, flags);
        put_attrs(&mut b, &Attrs { perm: (flags & F_CREAT != 0).then_some(mode), ..Default::default() });
        let (t, b) = self.call(OPEN, &b)?;
        Self::handle(t, &b)
    }

    pub fn reader(&mut self, p: &Path) -> io::Result<FileReader<'_>> {
        let size = self.stat(p)?.size.unwrap_or(0);
        let h = self.open(p, F_READ, 0)?;
        Ok(FileReader { s: self, h, next_off: 0, size, pending: VecDeque::new(), buf: Vec::new(), pos: 0, eof: false })
    }

    pub fn writer(&mut self, p: &Path, mode: u32) -> io::Result<FileWriter<'_>> {
        let h = self.open(p, F_WRITE | F_CREAT | F_TRUNC, mode)?;
        Ok(FileWriter { s: self, h, off: 0, pending: VecDeque::new() })
    }
}

/// Pipelined reader: keeps up to WINDOW read requests in flight.
pub struct FileReader<'a> {
    s: &'a mut Session,
    h: Vec<u8>,
    next_off: u64,
    size: u64, // hint from stat; reading continues past it if the file grew
    pending: VecDeque<(u32, u64, u32)>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl FileReader<'_> {
    fn request(&mut self) -> io::Result<()> {
        let mut b = Vec::new();
        put_str(&mut b, &self.h);
        put_u64(&mut b, self.next_off);
        put_u32(&mut b, CHUNK);
        let id = self.s.send(READ, &b)?;
        self.pending.push_back((id, self.next_off, CHUNK));
        self.next_off += CHUNK as u64;
        Ok(())
    }
    fn drain(&mut self) -> io::Result<()> {
        while let Some((id, ..)) = self.pending.pop_front() {
            self.s.wait(id)?;
        }
        Ok(())
    }
}

impl Read for FileReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            if self.eof && self.pending.is_empty() {
                return Ok(0);
            }
            while !self.eof && self.pending.len() < WINDOW && (self.next_off <= self.size || self.pending.is_empty()) {
                self.request()?;
            }
            let Some((id, off, len)) = self.pending.pop_front() else { continue };
            let (t, b) = self.s.wait(id)?;
            if t == DATA {
                let data = Cur(&b).bytes()?.to_vec();
                if (data.len() as u32) < len {
                    // short read: later in-flight offsets leave a gap; drop them and resume right after
                    self.drain()?;
                    self.next_off = off + data.len() as u64;
                    if data.is_empty() {
                        self.eof = true;
                    }
                }
                self.buf = data;
                self.pos = 0;
            } else {
                match status(t, &b) {
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        self.eof = true;
                        self.drain()?;
                    }
                    Err(e) => return Err(e),
                    Ok(()) => return Err(bad()),
                }
            }
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Drop for FileReader<'_> {
    fn drop(&mut self) {
        // stale responses would confuse the next request on this session
        let _ = self.drain();
        let h = std::mem::take(&mut self.h);
        let _ = self.s.close(&h);
    }
}

/// Pipelined writer. `flush()` waits for every outstanding write status, `finish()` also for the close.
pub struct FileWriter<'a> {
    s: &'a mut Session,
    h: Vec<u8>,
    off: u64,
    pending: VecDeque<u32>,
}

impl FileWriter<'_> {
    fn wait_one(&mut self) -> io::Result<()> {
        let Some(id) = self.pending.pop_front() else { return Ok(()) };
        let (t, b) = self.s.wait(id)?;
        status(t, &b)
    }
}

impl Write for FileWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(CHUNK as usize);
        let mut b = Vec::with_capacity(n + 32);
        put_str(&mut b, &self.h);
        put_u64(&mut b, self.off);
        put_str(&mut b, &data[..n]);
        let id = self.s.send(WRITE, &b)?;
        self.off += n as u64;
        self.pending.push_back(id);
        while self.pending.len() >= WINDOW {
            self.s.w.flush()?;
            self.wait_one()?;
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.s.w.flush()?;
        while !self.pending.is_empty() {
            self.wait_one()?;
        }
        Ok(())
    }
}

impl crate::vfs::Out for FileWriter<'_> {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.flush()?;
        let h = std::mem::take(&mut self.h);
        self.s.close(&h)
    }
}

impl Drop for FileWriter<'_> {
    fn drop(&mut self) {
        if self.h.is_empty() {
            return; // finished
        }
        while !self.pending.is_empty() {
            if self.wait_one().is_err() && self.pending.is_empty() {
                break;
            }
        }
        let h = std::mem::take(&mut self.h);
        let _ = self.s.close(&h);
    }
}

// ---------- hosts / ssh ----------

pub fn ssh_bin() -> String {
    std::env::var("XC_SSH").unwrap_or_else(|_| "ssh".into())
}

pub fn rclone_bin() -> String {
    std::env::var("XC_RCLONE").unwrap_or_else(|_| "rclone".into())
}

/// Names from `rclone listremotes`, without the trailing ':'. Empty if rclone isn't installed.
pub fn rclone_remotes() -> Vec<String> {
    let out = Command::new(rclone_bin()).arg("listremotes").stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    text.lines().filter_map(|l| l.trim().strip_suffix(':')).map(String::from).collect()
}

pub fn ctl_path() -> String {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
    format!("{dir}/xc-%C")
}

pub struct Host {
    pub dest: String, // [user@]host, may be a ~/.ssh/config alias
    pub port: Option<u16>,
    pub rclone: bool, // dest is an rclone remote, served by `rclone serve sftp --stdio`
    ui: Mutex<Option<Session>>, // session for listing and small ops from the UI side
}

impl Host {
    pub fn new(dest: String, port: Option<u16>) -> Host {
        Host { dest, port, rclone: false, ui: Mutex::new(None) }
    }

    pub fn rclone(remote: String) -> Host {
        Host { dest: remote, port: None, rclone: true, ui: Mutex::new(None) }
    }

    pub fn label(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.dest),
            None => self.dest.clone(),
        }
    }

    /// What to type to connect here again (home dir); same form as the F9 host list entries.
    pub fn address(&self) -> String {
        match self.port {
            Some(p) => format!("sftp://{}:{p}", self.dest),
            None if self.rclone && !self.dest.contains(':') => format!("{}:", self.dest),
            None => self.dest.clone(), // host, or remote:bucket
        }
    }

    pub fn ssh(&self) -> Command {
        let mut c = Command::new(ssh_bin());
        c.arg("-o").arg(format!("ControlPath={}", ctl_path()));
        if let Some(p) = self.port {
            c.arg("-p").arg(p.to_string());
        }
        c
    }

    pub fn master_alive(&self) -> bool {
        if self.rclone {
            return true; // no master: each session is its own rclone process
        }
        let mut c = self.ssh();
        c.args(["-O", "check", "--"]).arg(&self.dest);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// Start the ControlMaster. `batch`: no prompts, errors come back as text. Otherwise ssh talks to
    /// the real terminal (the caller suspends the TUI) so the user can answer password/host-key prompts.
    pub fn start_master(&self, batch: bool) -> io::Result<()> {
        let mut c = self.ssh();
        c.args(["-o", "ControlMaster=yes", "-o", "ControlPersist=10m", "-N", "-f"]);
        // -f leaves a daemon holding our stderr; a pipe would never hit EOF, so use a file
        let errf = std::env::temp_dir().join(format!("xc-ssh-{}.err", std::process::id()));
        if batch {
            c.args(["-o", "BatchMode=yes"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(File::create(&errf)?);
        }
        c.arg("--").arg(&self.dest);
        let ok = c.status()?.success();
        let err = std::fs::read_to_string(&errf).unwrap_or_default();
        let _ = std::fs::remove_file(&errf);
        if ok {
            Ok(())
        } else {
            let msg = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("ssh failed").to_string();
            Err(io::Error::other(msg))
        }
    }

    pub fn session(&self) -> io::Result<Session> {
        if self.rclone {
            let mut c = Command::new(rclone_bin());
            // remote names can't contain '/' or ':', so anything that does is already an rclone path (tests use "/")
            let spec = if self.dest.contains(['/', ':']) { self.dest.clone() } else { format!("{}:", self.dest) };
            // no dir cache: our jobs run in other rclone processes, the UI session must see their changes
            // --timeout: rclone drops a stalled HTTP connection and retries on a new one, well before our REPLY_TIMEOUT
            c.args(["serve", "sftp", "--stdio", "--dir-cache-time", "0s", "--timeout", "20s", "--contimeout", "10s"]).arg(spec);
            return Session::spawn(c);
        }
        let mut c = self.ssh();
        c.args(["-o", "ControlMaster=no", "-o", "BatchMode=yes", "-s", "--"]).arg(&self.dest).arg("sftp");
        Session::spawn(c)
    }

    /// Run `f` on the UI session, (re)connecting it as needed.
    pub fn with_ui<T>(&self, f: impl FnOnce(&mut Session) -> io::Result<T>) -> io::Result<T> {
        let mut g = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(self.session()?);
        }
        let r = f(g.as_mut().expect("just set"));
        if let Err(e) = &r
            && matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe | io::ErrorKind::InvalidData | io::ErrorKind::TimedOut)
        {
            *g = None; // reconnect next time
        }
        r
    }

    /// `ssh -t host 'cd <dir> || exit; <cmd>'` (cmd None = login shell).
    pub fn remote_cmd(&self, dir: &Path, cmd: Option<&str>) -> Command {
        let q = format!("'{}'", dir.display().to_string().replace('\'', r"'\''"));
        let run = match cmd {
            Some(c) => format!("cd {q} || exit; {c}"), // not &&: in `a; b` only a would depend on it,
            None => format!("cd {q} && exec \"${{SHELL:-/bin/sh}}\" -l"),
        };
        let mut c = self.ssh();
        c.args(["-t", "-q", "-o", "ControlMaster=no", "--"]).arg(&self.dest).arg(run);
        c
    }
}

/// `sftp://[user@]host[:port][/path]` or `[user@]host:path`. Path "" means the remote home.
pub fn parse_remote(s: &str) -> Option<(String, Option<u16>, String)> {
    if let Some(rest) = s.strip_prefix("sftp://") {
        let (auth, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        let path = if path.is_empty() { String::new() } else { format!("/{path}") };
        let (dest, port) = match auth.rsplit_once(':') {
            Some((d, p)) if p.parse::<u16>().is_ok() => (d, p.parse().ok()),
            _ => (auth, None),
        };
        return (!dest.is_empty()).then(|| (dest.to_string(), port, path));
    }
    let (dest, path) = s.split_once(':')?;
    let host = dest.rsplit('@').next().unwrap_or(dest);
    let ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !dest.starts_with('-');
    ok.then(|| (dest.to_string(), None, path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tmp;
    use std::fs;

    const SERVER: &str = "/usr/lib/openssh/sftp-server";

    fn session(dir: &Path) -> Option<Session> {
        if !Path::new(SERVER).exists() {
            eprintln!("skipping: no {SERVER}");
            return None;
        }
        let mut c = Command::new(SERVER);
        c.current_dir(dir);
        Some(Session::spawn(c).unwrap())
    }

    /// A session whose server sends these replies (type, body after the request id), then `dies` or stays silent.
    /// Requests are numbered from 1, so replies can be written down in advance.
    fn canned(dir: &Path, replies: &[(u8, Vec<u8>)], dies: bool) -> Session {
        let mut out = vec![0, 0, 0, 5, VERSION, 0, 0, 0, 3];
        for (i, (ty, body)) in replies.iter().enumerate() {
            put_u32(&mut out, 5 + body.len() as u32);
            out.push(*ty);
            put_u32(&mut out, i as u32 + 1);
            out.extend(body);
        }
        let file = dir.join(format!("replies-{}", fs::read_dir(dir).unwrap().count()));
        fs::write(&file, out).unwrap();
        let mut c = Command::new("sh");
        c.args(["-c", if dies { "cat \"$0\"" } else { "cat \"$0\"; cat >/dev/null" }]).arg(file);
        Session::spawn(c).unwrap()
    }

    fn st(code: u32) -> (u8, Vec<u8>) {
        let mut b = Vec::new();
        put_u32(&mut b, code);
        put_str(&mut b, b"");
        put_str(&mut b, b"");
        (STATUS, b)
    }

    fn handle() -> (u8, Vec<u8>) {
        (HANDLE, vec![0, 0, 0, 1, b'h'])
    }

    #[test]
    fn hostile_names_are_refused() {
        let t = tmp("names");
        let list = |names: &[&str]| {
            let mut b = Vec::new();
            put_u32(&mut b, names.len() as u32);
            for n in names {
                put_str(&mut b, n.as_bytes());
                put_str(&mut b, b"long");
                put_attrs(&mut b, &Attrs::default());
            }
            canned(&t, &[handle(), (NAME, b), st(1), st(0)], false).read_dir(Path::new("/d"))
        };
        for bad in ["../up", "/etc/x", "a/b", "", "nul\0"] {
            assert!(list(&["ok", bad]).is_err(), "{bad:?}");
        }
        // repeated: a link and then a dir of the same name would write through the link
        let names: Vec<_> = list(&[".", "..", "a", "..b", "a"]).unwrap().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["a", "..b"]);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn failed_close_fails_the_upload() {
        use crate::vfs::Vfs;
        let t = tmp("close");
        let up = |close: u32| {
            let mut v = Vfs::Sftp(canned(&t, &[handle(), st(0), st(close)], false));
            let mut w = v.create(Path::new("/f"), 0o644).unwrap();
            w.write_all(b"data").unwrap();
            w.finish()
        };
        assert!(up(0).is_ok());
        assert!(up(4).is_err());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn dead_connection_is_not_a_missing_file() {
        use crate::vfs::Endpoint;
        let t = tmp("dead");
        let look = |s: Session| {
            let mut h = Host::new("h".into(), None);
            h.ui = Mutex::new(Some(s));
            Endpoint::Sftp(h.into()).lookup(Path::new("/f"), false)
        };
        assert!(look(canned(&t, &[st(2)], false)).unwrap().is_none());
        assert!(look(canned(&t, &[st(3)], false)).is_err()); // permission denied
        assert!(look(canned(&t, &[], true)).is_err());
        assert!(Endpoint::Local.lookup(&t.join("nope/x"), true).unwrap().is_none());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn remote_command_needs_its_dir() {
        let t = tmp("rcmd");
        fs::write(t.join("keep"), "x").unwrap();
        let run = |dir: &Path| {
            let c = Host::new("h".into(), None).remote_cmd(dir, Some("true; rm keep"));
            let line = c.get_args().last().unwrap().to_os_string();
            Command::new("sh").arg("-c").arg(line).current_dir(&t).stderr(Stdio::null()).status().unwrap().success()
        };
        assert!(!run(&t.join("gone")));
        assert!(t.join("keep").exists());
        assert!(run(&t));
        assert!(!t.join("keep").exists());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn parses_addresses() {
        assert_eq!(parse_remote("blue:"), Some(("blue".into(), None, "".into())));
        assert_eq!(parse_remote("me@blue.ext:/var/log"), Some(("me@blue.ext".into(), None, "/var/log".into())));
        assert_eq!(parse_remote("sftp://me@h:2222/srv"), Some(("me@h".into(), Some(2222), "/srv".into())));
        assert_eq!(parse_remote("sftp://h"), Some(("h".into(), None, "".into())));
        assert_eq!(parse_remote("/abs/path"), None);
        assert_eq!(parse_remote("-oProxyCommand=x:y"), None);
        assert_eq!(parse_remote("my file.txt"), None);
    }

    #[test]
    fn host_address_reconnects() {
        assert_eq!(Host::new("me@h".into(), None).address(), "me@h");
        assert_eq!(parse_remote(&Host::new("me@h".into(), Some(2222)).address()), Some(("me@h".into(), Some(2222), "".into())));
        assert_eq!(parse_remote(&Host::rclone("s3".into()).address()), Some(("s3".into(), None, "".into())));
        assert_eq!(parse_remote(&Host::rclone("s3:bkt".into()).address()), Some(("s3".into(), None, "bkt".into())));
    }

    #[test]
    fn stuck_server_times_out() {
        let t = tmp("stuck");
        let Some(mut s) = session(&t) else { return };
        s.timeout = Duration::from_millis(200);
        // SAFETY: signalling our own child
        unsafe { libc::kill(s.child.id() as i32, libc::SIGSTOP) };
        assert_eq!(s.stat(&t).unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert_eq!(s.stat(&t).unwrap_err().kind(), io::ErrorKind::TimedOut); // stays dead, no second wait
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn chmod_only_touches_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let t = tmp("chmod");
        let Some(mut s) = session(&t) else { return };
        let f = t.join("f");
        fs::write(&f, "x").unwrap();
        let before = fs::metadata(&f).unwrap().modified().unwrap();
        s.chmod(&f, 0o640).unwrap();
        let m = fs::metadata(&f).unwrap();
        assert_eq!(m.permissions().mode() & 0o7777, 0o640);
        assert_eq!(m.modified().unwrap(), before);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn protocol_roundtrip() {
        let t = tmp("sftp");
        let Some(mut s) = session(&t) else { return };
        assert_eq!(s.realpath(Path::new(".")).unwrap(), fs::canonicalize(&t).unwrap());

        // > WINDOW * CHUNK so the pipeline wraps around
        let data: Vec<u8> = (0..5_000_000u32).map(|i| (i % 251) as u8).collect();
        let f = t.join("big.bin");
        {
            let mut w = s.writer(&f, 0o640).unwrap();
            w.write_all(&data).unwrap();
            w.flush().unwrap();
        }
        assert_eq!(fs::read(&f).unwrap(), data);
        let mut back = Vec::new();
        s.reader(&f).unwrap().read_to_end(&mut back).unwrap();
        assert_eq!(back.len(), data.len());
        assert!(back == data);
        // session still usable after reader drop (no stale responses)
        assert_eq!(s.stat(&f).unwrap().size, Some(data.len() as u64));
        assert_eq!(s.stat(&f).unwrap().mode(), 0o640);

        // empty file
        drop(s.writer(&t.join("empty"), 0o644).unwrap());
        let mut e = Vec::new();
        s.reader(&t.join("empty")).unwrap().read_to_end(&mut e).unwrap();
        assert!(e.is_empty());

        s.mkdir(&t.join("d"), 0o755).unwrap();
        s.symlink(Path::new("big.bin"), &t.join("d/ln")).unwrap();
        assert!(s.lstat(&t.join("d/ln")).unwrap().is_link());
        assert_eq!(s.read_link(&t.join("d/ln")).unwrap(), PathBuf::from("big.bin"));
        let mut names: Vec<_> = s.read_dir(&t).unwrap().into_iter().map(|(n, _)| n.into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, vec!["big.bin", "d", "empty"]);
        assert!(s.read_dir(&t).unwrap().iter().any(|(n, a)| n == "d" && a.is_dir()));

        // rename over an existing file
        s.rename(&t.join("empty"), &t.join("big.bin")).unwrap();
        assert_eq!(fs::metadata(&f).unwrap().len(), 0);

        let mt = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        s.set_meta(&f, 0o600, mt).unwrap();
        assert_eq!(fs::metadata(&f).unwrap().modified().unwrap(), mt);

        assert_eq!(s.stat(&t.join("nope")).unwrap_err().kind(), io::ErrorKind::NotFound);
        s.remove(&t.join("d/ln")).unwrap();
        s.rmdir(&t.join("d")).unwrap();
        s.remove(&f).unwrap();
        assert!(fs::read_dir(&t).unwrap().next().is_none());
        fs::remove_dir_all(&t).unwrap();
    }
}
