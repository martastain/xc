//! F3/F4 on a file that isn't local: fetch it into a temp dir, open it, upload the edit.
use super::{Act, App, Mode};
use crate::vfs::Endpoint;
use crate::{jobs, ops, preview, shell};
use ratatui::DefaultTerminal;
use std::path::{Path, PathBuf};
use std::{env, fs};

impl App {
    /// F3/F4 on a file that isn't local: a job runs `get` to put it in a temp dir, then `open_fetched`
    /// opens it. `get` returns what F4 needs to upload it again.
    pub(super) fn fetch(&mut self, title: String, name: &std::ffi::OsStr, get: impl FnOnce(&Path, &jobs::Progress) -> Result<Option<(Endpoint, PathBuf, u32)>, String> + Send + 'static) {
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
    pub(super) fn open_fetched(&mut self, term: &mut DefaultTerminal) {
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
}

/// A remote or archived file copied to a temp dir by a job, ready for F3/F4.
pub(super) struct Fetched {
    title: String, // of the job that fetched it
    tmp: TmpDir,
    local: PathBuf,
    upload: Option<(Endpoint, PathBuf, u32)>, // F4: where the edited file goes back, and its mode
}

/// Pager or editor for F3/F4: environment variable and fallback command.
pub(super) fn viewer(edit: bool) -> (&'static str, &'static str) {
    // -c: paint from the top, else less bottom-aligns short files
    let pager = if preview::bat_available() { "bat --style=plain --paging=always --pager='less -Rc'" } else { "less -c" };
    if edit { ("EDITOR", "vi") } else { ("PAGER", pager) }
}

pub(super) fn upload_title(ep: &Endpoint, file: &Path) -> String {
    let host = if let Endpoint::Sftp(h) = ep { h.label() } else { String::new() };
    format!("Upload {host}:{}", file.display())
}

fn not_uploaded(e: &std::io::Error, local: &Path) -> String {
    format!("upload failed: {e}\nThe remote file may be incomplete. Your edited copy is kept in\n{}", local.display())
}

/// Private (0700) temp dir, removed on drop. Each has its own name, so a kept one is never reused.
pub(crate) struct TmpDir(pub(crate) PathBuf);

impl TmpDir {
    pub(crate) fn new() -> std::io::Result<TmpDir> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
