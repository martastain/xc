//! Reading and writing remote files with many requests in flight; one at a time would be bound by latency.
use super::session::Session;
use super::wire::*;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::Path;

const CHUNK: u32 = 32 * 1024;
const WINDOW: usize = 64; // requests in flight: 2 MiB

impl Session {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tmp;
    use crate::sftp::testing::*;
    use std::fs;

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
}
