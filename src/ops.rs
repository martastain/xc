use crate::jobs::Progress;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

pub const CANCELLED: &str = "cancelled";

/// Resolve sources + typed destination into (src, dst) pairs, mc style:
/// existing dir = copy into it; otherwise a single source is copied to that name.
pub fn plan(srcs: &[PathBuf], dest: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let into_dir = dest.is_dir();
    if !into_dir && srcs.len() > 1 {
        return Err(format!("{} is not a directory", dest.display()));
    }
    let mut pairs = Vec::new();
    for s in srcs {
        let d = if into_dir { dest.join(s.file_name().unwrap_or_default()) } else { dest.to_path_buf() };
        if &d == s {
            return Err(format!("{} would be copied onto itself", s.display()));
        }
        if d.starts_with(s) {
            return Err(format!("cannot copy {} into itself", s.display()));
        }
        pairs.push((s.clone(), d));
    }
    Ok(pairs)
}

pub fn conflicts(pairs: &[(PathBuf, PathBuf)]) -> usize {
    pairs.iter().filter(|(_, d)| fs::symlink_metadata(d).is_ok()).count()
}

/// Copy or move. Errors don't stop the job: each failure is reported and the rest continues.
pub fn run(pairs: &[(PathBuf, PathBuf)], mv: bool, p: &Progress) -> Vec<String> {
    if !mv {
        p.total.store(pairs.iter().map(|(s, _)| tree_size(s)).sum(), Relaxed);
    }
    let mut errs = Vec::new();
    for (s, d) in pairs {
        if mv { move_one(s, d, p, &mut errs) } else { copy_rec(s, d, p, &mut errs) };
        if p.cancelled() {
            errs.retain(|e| !e.ends_with(CANCELLED));
            errs.push(CANCELLED.into());
            break;
        }
    }
    errs
}

pub fn delete(paths: &[PathBuf], p: &Progress) -> Vec<String> {
    let mut errs = Vec::new();
    for path in paths {
        if let Err(e) = remove(path, p) {
            errs.push(format!("{}: {e}", path.display()));
        }
        if p.cancelled() {
            break;
        }
    }
    errs
}

pub fn tree_size(path: &Path) -> u64 {
    let Ok(m) = fs::symlink_metadata(path) else { return 0 };
    if !m.is_dir() {
        return m.len();
    }
    fs::read_dir(path).map(|rd| rd.flatten().map(|e| tree_size(&e.path())).sum()).unwrap_or(0)
}

fn move_one(s: &Path, d: &Path, p: &Progress, errs: &mut Vec<String>) {
    match fs::rename(s, d) {
        Ok(()) => drop(p.files.fetch_add(1, Relaxed)),
        // other filesystem, or merging into an existing dir: copy, then delete the source
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices || d.is_dir() => {
            p.total.fetch_add(tree_size(s), Relaxed);
            let before = errs.len();
            copy_rec(s, d, p, errs);
            // only delete the source if every file made it
            if errs.len() == before && !p.cancelled()
                && let Err(e) = remove(s, p) {
                    errs.push(format!("{}: {e}", s.display()));
                }
        }
        Err(e) => errs.push(format!("{}: {e}", s.display())),
    }
}

fn copy_rec(s: &Path, d: &Path, p: &Progress, errs: &mut Vec<String>) {
    if p.cancelled() {
        return;
    }
    let r = (|| -> io::Result<()> {
        let m = fs::symlink_metadata(s)?;
        if m.file_type().is_symlink() {
            if fs::symlink_metadata(d).is_ok() {
                remove(d, &Progress::default())?;
            }
            symlink(fs::read_link(s)?, d)
        } else if m.is_dir() {
            fs::create_dir_all(d)?;
            for e in fs::read_dir(s)? {
                let e = e?;
                copy_rec(&e.path(), &d.join(e.file_name()), p, errs);
            }
            fs::set_permissions(d, m.permissions())
        } else {
            p.set_current(s.file_name().unwrap_or_default().to_string_lossy());
            copy_file(s, d, &m, p)
        }
    })();
    if let Err(e) = r {
        errs.push(format!("{}: {e}", s.display()));
    }
}

/// Chunked copy with progress and cancel; keeps mode and mtime; never leaves a partial file.
fn copy_file(s: &Path, d: &Path, m: &fs::Metadata, p: &Progress) -> io::Result<()> {
    let mut r = File::open(s)?;
    let mut w = File::create(d)?;
    let res = (|| {
        let mut buf = vec![0; (m.len() as usize + 1).min(1 << 20)];
        loop {
            if p.cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, CANCELLED));
            }
            let n = match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            w.write_all(&buf[..n])?;
            p.add(n as u64);
        }
        w.set_permissions(m.permissions())?;
        if let Ok(t) = m.modified() {
            let _ = w.set_modified(t);
        }
        Ok(())
    })();
    if res.is_err() {
        drop(w);
        let _ = fs::remove_file(d);
    } else {
        p.files.fetch_add(1, Relaxed);
    }
    res
}

/// Recursive delete that counts files and honours cancel. Doesn't follow symlinks.
pub fn remove(path: &Path, p: &Progress) -> io::Result<()> {
    if p.cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, CANCELLED));
    }
    let m = fs::symlink_metadata(path)?;
    if m.is_dir() {
        for e in fs::read_dir(path)? {
            remove(&e?.path(), p)?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)?;
        p.files.fetch_add(1, Relaxed);
        Ok(())
    }
}

#[cfg(test)]
pub fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("xc-test-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_rules() {
        let t = tmp("plan");
        let (a, b) = (t.join("a"), t.join("b"));
        fs::create_dir(&a).unwrap();
        fs::write(&b, "x").unwrap();
        assert_eq!(plan(std::slice::from_ref(&b), &a).unwrap(), vec![(b.clone(), a.join("b"))]);
        assert_eq!(plan(std::slice::from_ref(&b), &t.join("c")).unwrap()[0].1, t.join("c"));
        assert!(plan(&[a.clone(), b.clone()], &t.join("nope")).is_err());
        assert!(plan(std::slice::from_ref(&a), &a.join("sub")).is_err());
        assert!(plan(std::slice::from_ref(&t), &a).is_err());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn copy_move_delete_tree() {
        let t = tmp("tree");
        let src = t.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub/f"), "hello").unwrap();
        symlink("sub/f", src.join("link")).unwrap();
        let p = Progress::default();

        let dst = t.join("dst");
        assert!(run(&plan(std::slice::from_ref(&src), &dst).unwrap(), false, &p).is_empty());
        assert_eq!(fs::read_to_string(dst.join("sub/f")).unwrap(), "hello");
        assert_eq!(fs::read_link(dst.join("link")).unwrap(), PathBuf::from("sub/f"));
        assert_eq!(p.bytes.load(Relaxed), 5);
        assert_eq!(p.total.load(Relaxed), tree_size(&src));

        let moved = t.join("moved");
        fs::create_dir(&moved).unwrap();
        let pairs = plan(std::slice::from_ref(&dst), &moved).unwrap();
        assert_eq!(conflicts(&pairs), 0);
        assert!(run(&pairs, true, &p).is_empty());
        assert!(!dst.exists());
        assert!(moved.join("dst/sub/f").exists());

        assert!(delete(&[moved.clone(), src.clone()], &p).is_empty());
        assert!(!moved.exists() && !src.exists());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn cancel_leaves_no_partial_file() {
        let t = tmp("cancel");
        fs::write(t.join("big"), vec![1u8; 3 << 20]).unwrap();
        let p = Progress::default();
        p.cancel.store(true, Relaxed);
        let errs = run(&[(t.join("big"), t.join("copy"))], false, &p);
        assert_eq!(errs, vec![CANCELLED.to_string()]);
        assert!(!t.join("copy").exists());
        fs::remove_dir_all(&t).unwrap();
    }
}
