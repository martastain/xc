//! One SFTP session: a child process, requests and their replies, and the filesystem calls.
use super::wire::*;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Session {
    child: Child,
    pub(super) w: BufWriter<ChildStdin>,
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

    pub(super) fn send(&mut self, ty: u8, body: &[u8]) -> io::Result<u32> {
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

    pub(super) fn wait(&mut self, id: u32) -> io::Result<(u8, Vec<u8>)> {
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

    pub(super) fn call(&mut self, ty: u8, body: &[u8]) -> io::Result<(u8, Vec<u8>)> {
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

    pub(super) fn handle(t: u8, b: &[u8]) -> io::Result<Vec<u8>> {
        if t != HANDLE {
            status(t, b)?;
            return Err(bad());
        }
        Ok(Cur(b).bytes()?.to_vec())
    }

    pub(super) fn close(&mut self, h: &[u8]) -> io::Result<()> {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tmp;
    use crate::sftp::testing::*;
    use std::fs;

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
