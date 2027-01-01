//! Copy / move / delete over any pair of endpoints (local, sftp), with progress and cancel.
use crate::jobs::Progress;
use crate::vfs::{Endpoint, Meta, Vfs};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

pub const CANCELLED: &str = "cancelled";

/// Resolve sources + destination into (src, dst) pairs, mc style: an existing dir means
/// "copy into it"; otherwise a single source is copied to that name.
/// `same` = both sides on the same endpoint, so copying something into itself is possible.
pub fn plan(srcs: &[PathBuf], dest: &Path, into_dir: bool, same: bool) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    if !into_dir && srcs.len() > 1 {
        return Err(format!("{} is not a directory", dest.display()));
    }
    let mut pairs = Vec::new();
    for s in srcs {
        let d = if into_dir { dest.join(s.file_name().unwrap_or_default()) } else { dest.to_path_buf() };
        if same && &d == s {
            return Err(format!("{} would be copied onto itself", s.display()));
        }
        if same && d.starts_with(s) {
            return Err(format!("cannot copy {} into itself", s.display()));
        }
        pairs.push((s.clone(), d));
    }
    Ok(pairs)
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, CANCELLED)
}

/// Copy or move. Errors don't stop the job: each failure is reported and the rest continues.
pub fn run(src: &Endpoint, dst: &Endpoint, pairs: &[(PathBuf, PathBuf)], mv: bool, p: &Progress) -> Vec<String> {
    let (mut sv, mut dv) = match (src.open(), dst.open()) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return vec![format!("connect: {e}")],
    };
    let same = src.same(dst);
    if !mv {
        p.total.store(pairs.iter().map(|(s, _)| tree_size(&mut sv, s)).sum(), Relaxed);
    }
    let mut errs = Vec::new();
    for (s, d) in pairs {
        if mv {
            move_one(&mut sv, &mut dv, same, s, d, p, &mut errs)
        } else {
            copy_rec(&mut sv, s, &mut dv, d, p, &mut errs)
        };
        if p.cancelled() {
            errs.retain(|e| !e.ends_with(CANCELLED));
            errs.push(CANCELLED.into());
            break;
        }
    }
    errs
}

pub fn delete(ep: &Endpoint, paths: &[PathBuf], p: &Progress) -> Vec<String> {
    let mut v = match ep.open() {
        Ok(v) => v,
        Err(e) => return vec![format!("connect: {e}")],
    };
    let mut errs = Vec::new();
    for path in paths {
        if let Err(e) = remove(&mut v, path, p) {
            errs.push(format!("{}: {e}", path.display()));
        }
        if p.cancelled() {
            break;
        }
    }
    errs
}

pub fn tree_size(v: &mut Vfs, path: &Path) -> u64 {
    measure(v, path, &Progress::default(), &mut Vec::new())
}

/// Size of everything under `path`, symlinks not followed. What can't be read is reported and counts as 0.
pub fn measure(v: &mut Vfs, path: &Path, p: &Progress, errs: &mut Vec<String>) -> u64 {
    match v.stat(path, false) {
        Ok(m) => measure_rec(v, path, &m, p, errs),
        Err(e) => {
            errs.push(format!("{}: {e}", path.display()));
            0
        }
    }
}

fn measure_rec(v: &mut Vfs, path: &Path, m: &Meta, p: &Progress, errs: &mut Vec<String>) -> u64 {
    if p.cancelled() {
        return 0;
    }
    if !m.is_dir {
        p.files.fetch_add(1, Relaxed);
        return m.size;
    }
    match v.read_dir(path) {
        Ok(es) => es.iter().map(|(n, m)| measure_rec(v, &path.join(n), m, p, errs)).sum(),
        Err(e) => {
            errs.push(format!("{}: {e}", path.display()));
            0
        }
    }
}

pub fn tree_size_local(path: &Path) -> u64 {
    tree_size(&mut Vfs::Local, path)
}

fn move_one(sv: &mut Vfs, dv: &mut Vfs, same: bool, s: &Path, d: &Path, p: &Progress, errs: &mut Vec<String>) {
    if same {
        match sv.rename(s, d) {
            Ok(()) => {
                p.files.fetch_add(1, Relaxed);
                return;
            }
            // local: other filesystem or merging into an existing dir → copy + delete.
            // sftp gives no useful error kinds; fall back the same way (source goes only if the copy is complete)
            Err(e) if matches!(sv, Vfs::Local) && e.kind() != io::ErrorKind::CrossesDevices && !d.is_dir() => {
                return errs.push(format!("{}: {e}", s.display()));
            }
            Err(_) => {}
        }
    }
    p.total.fetch_add(tree_size(sv, s), Relaxed);
    let before = errs.len();
    copy_rec(sv, s, dv, d, p, errs);
    if errs.len() == before
        && !p.cancelled()
        && let Err(e) = remove(sv, s, p)
    {
        errs.push(format!("{}: {e}", s.display()));
    }
}

fn copy_rec(sv: &mut Vfs, s: &Path, dv: &mut Vfs, d: &Path, p: &Progress, errs: &mut Vec<String>) {
    if p.cancelled() {
        return;
    }
    let r = (|| -> io::Result<()> {
        let m = sv.stat(s, false)?;
        if m.is_link {
            let target = sv.read_link(s)?;
            if dv.exists(d) {
                dv.remove_file(d)?;
            }
            dv.symlink(&target, d)
        } else if m.is_dir {
            dv.ensure_dir(d, m.mode | 0o700)?;
            for (name, _) in sv.read_dir(s)? {
                copy_rec(sv, &s.join(&name), dv, &d.join(&name), p, errs);
            }
            dv.set_meta(d, m.mode, m.mtime)
        } else {
            p.set_current(s.file_name().unwrap_or_default().to_string_lossy());
            copy_file(sv, s, dv, d, &m, p)
        }
    })();
    if let Err(e) = r {
        errs.push(format!("{}: {e}", s.display()));
    }
}

/// Chunked copy with progress and cancel; keeps mode and mtime; never leaves a partial file.
fn copy_file(sv: &mut Vfs, s: &Path, dv: &mut Vfs, d: &Path, m: &Meta, p: &Progress) -> io::Result<()> {
    match copy_data(sv, s, dv, d, m, p) {
        Ok(()) => {
            p.files.fetch_add(1, Relaxed);
            dv.set_meta(d, m.mode, m.mtime)
        }
        Err(e) => {
            let _ = dv.remove_file(d);
            Err(e)
        }
    }
}

fn copy_data(sv: &mut Vfs, s: &Path, dv: &mut Vfs, d: &Path, m: &Meta, p: &Progress) -> io::Result<()> {
    let mut r = sv.open_read(s)?;
    let mut w = dv.create(d, m.mode)?;
    let mut buf = vec![0; (m.size as usize + 1).min(256 * 1024)];
    loop {
        if p.cancelled() {
            return Err(cancelled());
        }
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted && !p.cancelled() => continue,
            Err(e) => return Err(e),
        };
        w.write_all(&buf[..n])?;
        p.add(n as u64);
    }
    w.flush()
}

/// F3/F4: copy one file (symlinks followed) to a local temp file. Returns the source's mode for `store`.
pub fn fetch(ep: &Endpoint, file: &Path, local: &Path, p: &Progress) -> io::Result<u32> {
    let mut v = ep.open()?;
    let m = v.stat(file, true)?;
    p.total.store(m.size, Relaxed);
    copy_file(&mut v, file, &mut Vfs::Local, local, &Meta { mode: 0o600, ..m }, p)?;
    Ok(m.mode)
}

/// F4: write the edited file back in place, so owner, hard links and symlinks survive. On error the
/// target may be incomplete: the caller must keep `local`.
pub fn store(ep: &Endpoint, local: &Path, file: &Path, mode: u32, p: &Progress) -> io::Result<()> {
    let mut v = ep.open()?;
    let m = Vfs::Local.stat(local, true)?;
    p.total.store(m.size, Relaxed);
    if p.cancelled() {
        return Err(cancelled()); // before `create` truncates the target
    }
    copy_data(&mut Vfs::Local, local, &mut v, file, &Meta { mode, ..m }, p)
}

/// Recursive delete that counts files and honours cancel. Doesn't follow symlinks.
pub fn remove(v: &mut Vfs, path: &Path, p: &Progress) -> io::Result<()> {
    if p.cancelled() {
        return Err(cancelled());
    }
    if v.stat(path, false)?.is_dir {
        for (name, _) in v.read_dir(path)? {
            remove(v, &path.join(name), p)?;
        }
        v.remove_dir(path)
    } else {
        v.remove_file(path)?;
        p.files.fetch_add(1, Relaxed);
        Ok(())
    }
}

/// Owner and group names of a local file, falling back to the numeric ids.
pub fn owner_names(path: &Path) -> io::Result<(String, String)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    // SAFETY: getpwuid/getgrgid return null or a pointer to static storage; we copy the name out at once (UI thread only)
    let user = unsafe { cname(libc::getpwuid(m.uid()).as_ref().map(|p| p.pw_name)) }.unwrap_or_else(|| m.uid().to_string());
    let group = unsafe { cname(libc::getgrgid(m.gid()).as_ref().map(|g| g.gr_name)) }.unwrap_or_else(|| m.gid().to_string());
    Ok((user, group))
}

unsafe fn cname(p: Option<*mut libc::c_char>) -> Option<String> {
    p.filter(|p| !p.is_null()).map(|p| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// lchown `path`, and with `recursive` everything under it (symlinks are changed, never followed).
/// Errors are collected per file so one unreadable entry doesn't stop the rest.
/// shortcut: runs on the UI thread, no progress/cancel; move to a job if huge trees make it hang.
pub fn chown_tree(path: &Path, u: Option<u32>, g: Option<u32>, recursive: bool, errs: &mut Vec<String>) {
    if let Err(e) = std::os::unix::fs::lchown(path, u, g) {
        errs.push(format!("{}: {e}", path.display()));
    }
    if recursive && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        match std::fs::read_dir(path) {
            Ok(es) => es.flatten().for_each(|e| chown_tree(&e.path(), u, g, true, errs)),
            Err(e) => errs.push(format!("{}: {e}", path.display())),
        }
    }
}

/// "name" or "1000" → id; "" → None (leave unchanged).
pub fn user_id(s: &str) -> Result<Option<u32>, String> {
    lookup(s, |c| unsafe { libc::getpwnam(c).as_ref().map(|p| p.pw_uid) }, "user")
}
pub fn group_id(s: &str) -> Result<Option<u32>, String> {
    lookup(s, |c| unsafe { libc::getgrnam(c).as_ref().map(|g| g.gr_gid) }, "group")
}

fn lookup(s: &str, by_name: impl FnOnce(*const libc::c_char) -> Option<u32>, what: &str) -> Result<Option<u32>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if let Ok(id) = s.parse() {
        return Ok(Some(id));
    }
    let c = std::ffi::CString::new(s).map_err(|_| format!("bad {what} name"))?;
    // SAFETY: valid C string; the result is copied out before any other lookup (UI thread only)
    by_name(c.as_ptr()).map(Some).ok_or_else(|| format!("no such {what}: {s}"))
}

/// Bulk rename: `edited` holds one new name per line for `old` (same order). Returns only the changed pairs;
/// Err explains why the whole edit is refused (nothing is renamed then).
pub fn rename_plan(dir: &Path, old: &[String], edited: &str) -> Result<Vec<(String, String)>, String> {
    let mut new: Vec<&str> = edited.lines().collect();
    while new.last() == Some(&"") {
        new.pop();
    }
    if new.len() != old.len() {
        return Err(format!("{} names for {} files: lines can't be added or removed", new.len(), old.len()));
    }
    let mut seen = std::collections::HashSet::new();
    for n in &new {
        if n.is_empty() || *n == "." || *n == ".." || n.contains('/') {
            return Err(format!("bad name: '{n}'"));
        }
        if !seen.insert(*n) {
            return Err(format!("two files would be named '{n}'"));
        }
    }
    let pairs: Vec<(String, String)> = old.iter().zip(new).filter(|(o, n)| o.as_str() != *n).map(|(o, n)| (o.clone(), n.to_string())).collect();
    for (_, n) in &pairs {
        // a target may be one of the renamed files (swap), never some other existing file
        if !old.iter().any(|o| o == n) && dir.join(n).symlink_metadata().is_ok() {
            return Err(format!("'{n}' already exists"));
        }
    }
    Ok(pairs)
}

/// Apply a rename_plan in two steps via temp names, so swaps and cycles work. Errors are collected;
/// a file that can't reach its new name goes back to its old one.
pub fn rename_apply(dir: &Path, pairs: &[(String, String)]) -> Vec<String> {
    let mut errs = Vec::new();
    let mut staged = Vec::new();
    for (i, (o, n)) in pairs.iter().enumerate() {
        let t = dir.join(format!(".xc-rename-{}-{i}", std::process::id()));
        match std::fs::rename(dir.join(o), &t) {
            Ok(()) => staged.push((t, o, n)),
            Err(e) => errs.push(format!("{o}: {e}")),
        }
    }
    for (t, o, n) in staged {
        let dest = dir.join(n);
        // fs::rename would replace; something may have appeared since the plan was checked
        let r = if dest.symlink_metadata().is_ok() { Err(io::Error::from(io::ErrorKind::AlreadyExists)) } else { std::fs::rename(&t, &dest) };
        if let Err(e) = r {
            errs.push(format!("{o} → {n}: {e}"));
            if let Err(e) = std::fs::rename(&t, dir.join(o)) {
                errs.push(format!("{o} left as {}: {e}", t.display()));
            }
        }
    }
    errs
}

#[cfg(test)]
pub fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("xc-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn lplan(srcs: &[PathBuf], dest: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        plan(srcs, dest, dest.is_dir(), true)
    }

    #[test]
    fn bulk_rename() {
        let t = tmp("bulk");
        for n in ["a", "b", "c", "other"] {
            fs::write(t.join(n), n).unwrap();
        }
        let old: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert!(rename_plan(&t, &old, "a\nb\n").unwrap_err().contains("removed"));
        assert!(rename_plan(&t, &old, "x\nx\nc").unwrap_err().contains("two files"));
        assert!(rename_plan(&t, &old, "a\nb/x\nc").unwrap_err().contains("bad name"));
        assert!(rename_plan(&t, &old, "a\n\nc").unwrap_err().contains("bad name"));
        assert!(rename_plan(&t, &old, "other\nb\nc").unwrap_err().contains("exists"));
        assert!(rename_plan(&t, &old, "a\nb\nc\n\n").unwrap().is_empty());
        // swap a<->b, rename c, trailing newline from the editor
        let pairs = rename_plan(&t, &old, "b\na\nd\n").unwrap();
        assert_eq!(pairs.len(), 3);
        assert!(rename_apply(&t, &pairs).is_empty());
        let read = |n: &str| fs::read_to_string(t.join(n)).unwrap();
        assert_eq!((read("a"), read("b"), read("d"), read("other")), ("b".into(), "a".into(), "c".into(), "other".into()));
        assert!(!t.join("c").exists());
        let _ = fs::remove_dir_all(&t);
    }

    #[test]
    fn plan_rules() {
        let t = tmp("plan");
        let (a, b) = (t.join("a"), t.join("b"));
        fs::create_dir(&a).unwrap();
        fs::write(&b, "x").unwrap();
        assert_eq!(lplan(std::slice::from_ref(&b), &a).unwrap(), vec![(b.clone(), a.join("b"))]);
        assert_eq!(lplan(std::slice::from_ref(&b), &t.join("c")).unwrap()[0].1, t.join("c"));
        assert!(lplan(&[a.clone(), b.clone()], &t.join("nope")).is_err());
        assert!(lplan(std::slice::from_ref(&a), &a.join("sub")).is_err());
        assert!(lplan(std::slice::from_ref(&t), &a).is_err());
        fs::remove_dir_all(&t).unwrap();
    }

    /// `links`: whether the backend does symlinks (rclone doesn't).
    fn tree_ops(src_ep: &Endpoint, dst_ep: &Endpoint, name: &str, links: bool) {
        let t = tmp(name);
        let src = t.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/f"), "hello").unwrap();
        if links {
            symlink("sub/f", src.join("link")).unwrap();
        }
        let p = Progress::default();

        let dst = t.join("dst");
        let e = run(src_ep, dst_ep, &lplan(std::slice::from_ref(&src), &dst).unwrap(), false, &p);
        assert!(e.is_empty(), "{e:?}");
        assert_eq!(fs::read_to_string(dst.join("sub/f")).unwrap(), "hello");
        if links {
            assert_eq!(fs::read_link(dst.join("link")).unwrap(), PathBuf::from("sub/f"));
        }
        assert_eq!(p.bytes.load(Relaxed), 5);
        // SFTP v3 carries whole seconds
        let secs = |p: PathBuf| fs::metadata(p).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs(dst.join("sub/f")), secs(src.join("sub/f")));

        let moved = t.join("moved");
        fs::create_dir(&moved).unwrap();
        let pairs = lplan(std::slice::from_ref(&dst), &moved).unwrap();
        assert!(run(src_ep, dst_ep, &pairs, true, &p).is_empty());
        assert!(!dst.exists());
        assert!(moved.join("dst/sub/f").exists());

        assert!(delete(dst_ep, &[moved.clone(), src.clone()], &p).is_empty());
        assert!(!moved.exists() && !src.exists());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn copy_move_delete_local() {
        tree_ops(&Endpoint::Local, &Endpoint::Local, "tree", true);
    }

    /// Same engine through real ssh to localhost (skipped when that doesn't work non-interactively).
    #[test]
    fn copy_move_delete_over_ssh() {
        let ok = std::process::Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=3", "localhost", "true"])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("skipping: no passwordless ssh localhost");
            return;
        }
        let h = std::sync::Arc::new(crate::sftp::Host::new("localhost".into(), None));
        h.start_master(true).unwrap();
        assert!(h.master_alive());
        let remote = Endpoint::Sftp(h);
        tree_ops(&Endpoint::Local, &remote, "up", true); // upload, then remote rename/delete
        tree_ops(&remote, &Endpoint::Local, "down", true); // download (move = copy + remote delete)
        tree_ops(&remote, &remote, "r2r", true);
        let _ = std::process::Command::new("ssh").args(["-o", &format!("ControlPath={}", crate::sftp::ctl_path()), "-O", "exit", "localhost"])
            .stderr(std::process::Stdio::null()).status();
    }

    /// rclone remotes go through the same sftp client (`rclone serve sftp --stdio`); a local path needs no config.
    #[test]
    fn copy_move_delete_over_rclone() {
        if std::process::Command::new(crate::sftp::rclone_bin()).arg("version").output().is_err() {
            eprintln!("skipping: no rclone");
            return;
        }
        let remote = Endpoint::Sftp(std::sync::Arc::new(crate::sftp::Host::rclone("/".into())));
        tree_ops(&Endpoint::Local, &remote, "rc-up", false);
        tree_ops(&remote, &Endpoint::Local, "rc-down", false);
    }

    #[test]
    fn measure_reports_and_cancels() {
        let t = tmp("measure");
        fs::create_dir_all(t.join("d/e")).unwrap();
        fs::write(t.join("d/f"), [0u8; 100]).unwrap();
        fs::write(t.join("d/e/g"), [0u8; 20]).unwrap();
        let (p, mut errs) = (Progress::default(), Vec::new());
        assert_eq!(measure(&mut Vfs::Local, &t, &p, &mut errs), 120);
        assert_eq!((p.files.load(Relaxed), errs.len()), (2, 0));
        assert_eq!(measure(&mut Vfs::Local, &t.join("nope"), &p, &mut errs), 0);
        assert_eq!(errs.len(), 1);
        p.cancel.store(true, Relaxed);
        assert_eq!(measure(&mut Vfs::Local, &t, &p, &mut errs), 0);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn fetch_and_store() {
        use std::os::unix::fs::PermissionsExt;
        let t = tmp("fetch");
        let (real, link, local) = (t.join("real"), t.join("link"), t.join("local"));
        fs::write(&real, "one").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("real", &link).unwrap();
        let mode = fetch(&Endpoint::Local, &link, &local, &Progress::default()).unwrap();
        assert_eq!((mode, fs::read(&local).unwrap()), (0o640, b"one".to_vec()));
        assert_eq!(fs::metadata(&local).unwrap().permissions().mode() & 0o777, 0o600);
        fs::write(&local, "edited").unwrap();
        store(&Endpoint::Local, &local, &link, mode, &Progress::default()).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"edited");
        // cancelled before it started: both files stay as they were
        fs::write(&local, "again").unwrap();
        let p = Progress::default();
        p.cancel.store(true, Relaxed);
        assert!(store(&Endpoint::Local, &local, &link, mode, &p).is_err());
        assert_eq!((fs::read(&local).unwrap(), fs::read(&real).unwrap()), (b"again".to_vec(), b"edited".to_vec()));
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn owner_lookup() {
        let t = tmp("owner");
        let (u, g) = owner_names(&t).unwrap();
        assert_eq!(user_id(&u).unwrap(), Some(unsafe { libc::getuid() }));
        assert_eq!(group_id(&g).unwrap(), Some(unsafe { libc::getgid() }));
        assert_eq!(user_id("").unwrap(), None);
        assert_eq!(user_id("42").unwrap(), Some(42));
        assert!(user_id("no-such-user-xc").is_err());
        // recursive chown to ourselves: walks the tree, doesn't follow the symlink out of it
        fs::create_dir_all(t.join("d/e")).unwrap();
        fs::write(t.join("d/e/f"), "x").unwrap();
        std::os::unix::fs::symlink("/", t.join("d/up")).unwrap();
        let mut errs = Vec::new();
        chown_tree(&t, user_id(&u).unwrap(), None, true, &mut errs);
        assert!(errs.is_empty(), "{errs:?}");
        chown_tree(&t.join("nope"), None, None, true, &mut errs);
        assert_eq!(errs.len(), 1);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn cancel_leaves_no_partial_file() {
        let t = tmp("cancel");
        fs::write(t.join("big"), vec![1u8; 3 << 20]).unwrap();
        let p = Progress::default();
        p.cancel.store(true, Relaxed);
        let errs = run(&Endpoint::Local, &Endpoint::Local, &[(t.join("big"), t.join("copy"))], false, &p);
        assert_eq!(errs, vec![CANCELLED.to_string()]);
        assert!(!t.join("copy").exists());
        fs::remove_dir_all(&t).unwrap();
    }
}
