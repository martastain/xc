//! Read-only archive browsing (zip, tar.*), extraction and packing.
//! Archive contents are untrusted input: see `safe()` and `no_symlink_on_way()`.
use crate::jobs::Progress;
use crate::ops::{cancelled, tree_size_local, CANCELLED};
use crate::panel::Entry;
use chrono::{Local, TimeZone};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Comp {
    None,
    Gz,
    Xz,
    Zst,
    Bz2,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Zip,
    Tar(Comp),
}

pub fn detect(name: &str) -> Option<Kind> {
    let n = name.to_lowercase();
    let ends = |exts: &[&str]| exts.iter().any(|e| n.ends_with(e));
    Some(if ends(&[".zip", ".jar"]) {
        Kind::Zip
    } else if ends(&[".tar.gz", ".tgz"]) {
        Kind::Tar(Comp::Gz)
    } else if ends(&[".tar.xz", ".txz"]) {
        Kind::Tar(Comp::Xz)
    } else if ends(&[".tar.zst", ".tzst"]) {
        Kind::Tar(Comp::Zst)
    } else if ends(&[".tar.bz2", ".tbz2", ".tbz"]) {
        Kind::Tar(Comp::Bz2)
    } else if ends(&[".tar"]) {
        Kind::Tar(Comp::None)
    } else {
        return None;
    })
}

#[derive(Clone, Debug)]
pub struct ArcEntry {
    pub path: PathBuf, // relative, sanitized
    pub is_dir: bool,
    pub size: u64,
    pub mtime: SystemTime,
    pub mode: u32,
    pub link: Option<PathBuf>,
    pub special: bool, // hardlink, device, fifo, absurd link: listed, never extracted
}

pub struct Index {
    pub path: PathBuf,
    pub kind: Kind,
    pub mtime: SystemTime, // of the archive file, for cache validation
    pub entries: Vec<ArcEntry>,
    pub unsafe_skipped: usize,
}

impl Index {
    pub fn read(path: &Path) -> io::Result<Index> {
        let kind = detect(&path.to_string_lossy()).ok_or_else(|| io::Error::other("not an archive"))?;
        let m = fs::metadata(path)?;
        if !m.is_file() {
            return Err(io::Error::other("not a regular file")); // opening a pipe would block
        }
        let mtime = m.modified().unwrap_or(UNIX_EPOCH);
        let mut ix = Index { path: path.to_path_buf(), kind, mtime, entries: Vec::new(), unsafe_skipped: 0 };
        each_entry(path, kind, &Progress::default(), |e, _| {
            match e {
                Some(e) => ix.entries.push(e),
                None => ix.unsafe_skipped += 1,
            }
            Ok(())
        })?;
        Ok(ix)
    }

    /// Children of `inner` ("" = root); dirs that exist only as path prefixes are synthesized.
    pub fn list(&self, inner: &Path) -> Vec<Entry> {
        let mut map: BTreeMap<OsString, Entry> = BTreeMap::new();
        for e in &self.entries {
            let Ok(rel) = e.path.strip_prefix(inner) else { continue };
            let mut comps = rel.components();
            let Some(first) = comps.next() else { continue };
            let os = first.as_os_str().to_os_string();
            if comps.next().is_some() {
                map.entry(os.clone()).or_insert_with(|| entry(os, true, 0, UNIX_EPOCH, 0o755, false));
            } else {
                map.insert(os.clone(), entry(os, e.is_dir, e.size, e.mtime, e.mode, e.link.is_some()));
            }
        }
        map.into_values().collect()
    }

    pub fn find(&self, inner: &Path) -> Option<&ArcEntry> {
        self.entries.iter().find(|e| e.path == inner)
    }

    pub fn is_dir(&self, inner: &Path) -> bool {
        inner.as_os_str().is_empty() || self.entries.iter().any(|e| e.path.starts_with(inner) && (e.path != inner || e.is_dir))
    }

    pub fn size_under(&self, inner: &Path) -> u64 {
        self.entries.iter().filter(|e| e.path.starts_with(inner)).map(|e| e.size).sum()
    }
}

fn entry(os: OsString, is_dir: bool, size: u64, mtime: SystemTime, mode: u32, is_link: bool) -> Entry {
    Entry { name: os.to_string_lossy().into_owned(), os, is_dir, is_link, size, mtime, mode }
}

/// Only plain relative paths survive; absolute paths and `..` are rejected (zip-slip).
fn safe(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Counts compressed bytes read, so tar progress works without knowing the unpacked size.
struct Counting<'a, R> {
    inner: R,
    p: &'a Progress,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.p.cancelled() {
            return Err(cancelled());
        }
        let n = self.inner.read(buf)?;
        self.p.add(n as u64);
        Ok(n)
    }
}

fn decoder<'a, R: Read + 'a>(r: R, c: Comp) -> io::Result<Box<dyn Read + 'a>> {
    let r = BufReader::new(r);
    Ok(match c {
        Comp::None => Box::new(r),
        Comp::Gz => Box::new(flate2::bufread::MultiGzDecoder::new(r)),
        Comp::Xz => Box::new(xz2::bufread::XzDecoder::new_multi_decoder(r)),
        Comp::Zst => Box::new(zstd::Decoder::with_buffer(r)?),
        Comp::Bz2 => Box::new(bzip2::bufread::MultiBzDecoder::new(r)),
    })
}

const MAX_LINK: u64 = 4096; // PATH_MAX

/// Walk every entry. `f` gets the sanitized entry (None = unsafe, skipped) and a reader for its data.
fn each_entry(
    path: &Path,
    kind: Kind,
    p: &Progress,
    mut f: impl FnMut(Option<ArcEntry>, &mut dyn Read) -> io::Result<()>,
) -> io::Result<()> {
    match kind {
        Kind::Zip => {
            let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
            for i in 0..z.len() {
                if p.cancelled() {
                    return Err(cancelled());
                }
                let mut zf = z.by_index(i).map_err(io::Error::other)?;
                let mtime = zf
                    .last_modified()
                    .and_then(|d| chrono::NaiveDateTime::try_from(d).ok())
                    .and_then(|d| Local.from_local_datetime(&d).single())
                    .map_or(UNIX_EPOCH, SystemTime::from);
                let is_link = zf.is_symlink();
                let mut link = None;
                if is_link {
                    // longer than any path: a decompression bomb
                    let mut t = Vec::new();
                    zf.by_ref().take(MAX_LINK + 1).read_to_end(&mut t)?;
                    link = (t.len() as u64 <= MAX_LINK).then(|| PathBuf::from(OsString::from_vec(t)));
                }
                let e = zf.enclosed_name().as_deref().and_then(safe).map(|path| ArcEntry {
                    path,
                    is_dir: zf.is_dir(),
                    size: zf.size(),
                    mtime,
                    mode: zf.unix_mode().map_or(if zf.is_dir() { 0o755 } else { 0o644 }, |m| m & 0o7777),
                    special: is_link && link.is_none(),
                    link,
                });
                f(e, &mut zf)?;
            }
        }
        Kind::Tar(c) => {
            let file = File::open(path)?;
            let mut ar = tar::Archive::new(decoder(Counting { inner: file, p }, c)?);
            for t in ar.entries()? {
                let mut t = t?;
                let h = t.header();
                let ty = h.entry_type();
                let (size, mode, mtime) = (h.size().unwrap_or(0), h.mode().unwrap_or(0o644) & 0o7777, h.mtime().unwrap_or(0));
                let link = if ty.is_symlink() { t.link_name()?.map(|l| l.into_owned()) } else { None };
                let e = safe(&t.path()?).map(|path| ArcEntry {
                    path,
                    is_dir: ty.is_dir(),
                    size,
                    mtime: UNIX_EPOCH + std::time::Duration::from_secs(mtime),
                    mode,
                    link,
                    special: !(ty.is_file() || ty.is_dir() || ty.is_symlink() || ty.is_contiguous()),
                });
                f(e, &mut t)?;
            }
        }
    }
    Ok(())
}

/// Extract (inner path, local destination) pairs. For tar, `p.total` is the compressed size
/// (progress counts compressed bytes read); for zip it's the unpacked size.
pub fn extract(ix: &Index, pairs: &[(PathBuf, PathBuf)], p: &Progress) -> Vec<String> {
    let mut errs = Vec::new();
    let total = match ix.kind {
        Kind::Tar(_) => fs::metadata(&ix.path).map_or(0, |m| m.len()),
        Kind::Zip => pairs.iter().map(|(s, _)| ix.size_under(s)).sum(),
    };
    p.total.store(total, Relaxed);
    let zip = ix.kind == Kind::Zip;
    let r = each_entry(&ix.path, ix.kind, p, |e, data| {
        let Some(e) = e else { return Ok(()) };
        let Some((s, d)) = pairs.iter().find(|(s, _)| e.path.starts_with(s)) else { return Ok(()) };
        // join("") would append a trailing slash, which breaks a selected single file
        let rel = e.path.strip_prefix(s).unwrap_or(Path::new(""));
        let out = if rel.as_os_str().is_empty() { d.clone() } else { d.join(rel) };
        p.set_current(e.path.to_string_lossy());
        if let Err(err) = write_entry(&e, data, d, &out, if zip { Some(p) } else { None }) {
            if p.cancelled() {
                return Err(err);
            }
            errs.push(format!("{}: {err}", e.path.display()));
        }
        Ok(())
    });
    if let Err(e) = r {
        errs.push(if p.cancelled() { CANCELLED.into() } else { format!("{}: {e}", ix.path.display()) });
    }
    errs
}

/// Refuse to create anything below a symlink between `root`'s parent and `out` (symlink escape).
fn no_symlink_on_way(root: &Path, out: &Path) -> io::Result<()> {
    let base = root.parent().unwrap_or(Path::new("/"));
    let mut cur = base.to_path_buf();
    for c in out.strip_prefix(base).unwrap_or(out).parent().into_iter().flat_map(Path::components) {
        cur.push(c);
        if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(io::Error::other(format!("refusing to write through symlink {}", cur.display())));
        }
    }
    Ok(())
}

fn write_entry(e: &ArcEntry, data: &mut dyn Read, root: &Path, out: &Path, bytes: Option<&Progress>) -> io::Result<()> {
    if e.special {
        return Err(io::Error::other("skipped (hardlink/device/fifo/bad link)"));
    }
    no_symlink_on_way(root, out)?;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::symlink_metadata(out).ok();
    if e.is_dir {
        if existing.as_ref().is_some_and(|m| !m.is_dir()) {
            fs::remove_file(out)?;
        }
        fs::create_dir_all(out)?;
        return fs::set_permissions(out, fs::Permissions::from_mode(e.mode | 0o700));
    }
    // never follow an existing symlink at the target, replace it
    if let Some(m) = existing {
        if m.is_dir() {
            return Err(io::Error::other("a directory is in the way"));
        }
        fs::remove_file(out)?;
    }
    if let Some(t) = &e.link {
        return symlink(t, out);
    }
    let mut w = File::create(out)?;
    let res = (|| {
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = data.read(&mut buf)?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n])?;
            if let Some(p) = bytes {
                p.add(n as u64);
                if p.cancelled() {
                    return Err(cancelled());
                }
            }
        }
        w.set_permissions(fs::Permissions::from_mode(e.mode & 0o777))?;
        let _ = w.set_modified(e.mtime);
        Ok(())
    })();
    if res.is_err() {
        drop(w);
        let _ = fs::remove_file(out);
    }
    res
}

// ---------- packing ----------

enum Enc {
    Plain(BufWriter<File>),
    Gz(flate2::write::GzEncoder<BufWriter<File>>),
    Xz(xz2::write::XzEncoder<BufWriter<File>>),
    Zst(zstd::Encoder<'static, BufWriter<File>>),
    Bz2(bzip2::write::BzEncoder<BufWriter<File>>),
}

impl Enc {
    fn new(f: File, c: Comp) -> io::Result<Enc> {
        let w = BufWriter::new(f);
        Ok(match c {
            Comp::None => Enc::Plain(w),
            Comp::Gz => Enc::Gz(flate2::write::GzEncoder::new(w, flate2::Compression::default())),
            Comp::Xz => Enc::Xz(xz2::write::XzEncoder::new(w, 6)),
            Comp::Zst => Enc::Zst(zstd::Encoder::new(w, 3)?),
            Comp::Bz2 => Enc::Bz2(bzip2::write::BzEncoder::new(w, bzip2::Compression::default())),
        })
    }
    /// Explicit finish: dropping an encoder swallows write errors (disk full = corrupt archive).
    fn finish(self) -> io::Result<()> {
        let mut w = match self {
            Enc::Plain(w) => w,
            Enc::Gz(e) => e.finish()?,
            Enc::Xz(e) => e.finish()?,
            Enc::Zst(e) => e.finish()?,
            Enc::Bz2(e) => e.finish()?,
        };
        w.flush()?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()
    }
}

impl Write for Enc {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Enc::Plain(w) => w.write(b),
            Enc::Gz(w) => w.write(b),
            Enc::Xz(w) => w.write(b),
            Enc::Zst(w) => w.write(b),
            Enc::Bz2(w) => w.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Enc::Plain(w) => w.flush(),
            Enc::Gz(w) => w.flush(),
            Enc::Xz(w) => w.flush(),
            Enc::Zst(w) => w.flush(),
            Enc::Bz2(w) => w.flush(),
        }
    }
}

/// Every path to store, depth-first, as (absolute, name relative to `base`). What can't be listed is reported.
fn walk(base: &Path, srcs: &[PathBuf], errs: &mut Vec<String>) -> Vec<(PathBuf, PathBuf)> {
    fn rec(base: &Path, p: &Path, out: &mut Vec<(PathBuf, PathBuf)>, errs: &mut Vec<String>) {
        out.push((p.to_path_buf(), p.strip_prefix(base).unwrap_or(p).to_path_buf()));
        if fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
            let mut kids: Vec<PathBuf> = match fs::read_dir(p).and_then(|rd| rd.map(|e| e.map(|e| e.path())).collect()) {
                Ok(k) => k,
                Err(e) => return errs.push(format!("{}: {e}", p.display())),
            };
            kids.sort();
            for k in kids {
                rec(base, &k, out, errs);
            }
        }
    }
    let mut out = Vec::new();
    for s in srcs {
        rec(base, s, &mut out, errs);
    }
    out
}

/// Pack `srcs` (names relative to `base`) into `out`; format from out's extension.
/// Unreadable files are skipped and reported; a write failure or cancel removes the partial archive.
pub fn pack(base: &Path, srcs: &[PathBuf], out: &Path, p: &Progress) -> Vec<String> {
    let Some(kind) = detect(&out.to_string_lossy()) else {
        return vec!["unknown archive type: use .zip, .tar, .tar.gz, .tar.xz, .tar.zst or .tar.bz2".into()];
    };
    p.total.store(srcs.iter().map(|s| tree_size_local(s)).sum(), Relaxed);
    let mut errs = Vec::new();
    let items = walk(base, srcs, &mut errs);
    let res = match kind {
        Kind::Zip => pack_zip(&items, out, p, &mut errs),
        Kind::Tar(c) => pack_tar(&items, out, c, p, &mut errs),
    };
    if let Err(e) = res {
        let _ = fs::remove_file(out);
        errs.push(if p.cancelled() { CANCELLED.into() } else { format!("{}: {e}", out.display()) });
    }
    errs
}

/// Metadata and, for a regular file, the open file of an item to pack; None (and a message) if it can't be packed.
fn open_item(abs: &Path, errs: &mut Vec<String>) -> Option<(fs::Metadata, Option<File>)> {
    let r = fs::symlink_metadata(abs).and_then(|m| {
        if m.is_dir() || m.file_type().is_symlink() {
            return Ok((m, None));
        }
        if !m.is_file() {
            return Err(io::Error::other("skipped (pipe, socket or device)")); // opening one can block forever
        }
        File::open(abs).map(|f| (m, Some(f)))
    });
    r.map_err(|e| errs.push(format!("{}: {e}", abs.display()))).ok()
}

fn pack_tar(items: &[(PathBuf, PathBuf)], out: &Path, c: Comp, p: &Progress, errs: &mut Vec<String>) -> io::Result<()> {
    let mut b = tar::Builder::new(Enc::new(File::create(out)?, c)?);
    b.follow_symlinks(false);
    for (abs, rel) in items {
        if abs == out {
            continue; // packing into a dir we're packing
        }
        let Some((m, file)) = open_item(abs, errs) else { continue };
        let mut h = tar::Header::new_gnu();
        h.set_metadata(&m);
        if m.file_type().is_symlink() {
            h.set_size(0);
            b.append_link(&mut h, rel, fs::read_link(abs)?)?;
        } else if let Some(f) = file {
            p.set_current(rel.to_string_lossy());
            // the header already says how long it is: a file that changes meanwhile must not break the archive
            let before = p.bytes.load(Relaxed);
            b.append_data(&mut h, rel, Counting { inner: f.take(m.len()), p }.chain(io::repeat(0)).take(m.len()))?;
            if p.bytes.load(Relaxed) - before < m.len() {
                errs.push(format!("{}: got shorter while packing, filled up with zeros", abs.display()));
            }
            p.files.fetch_add(1, Relaxed);
        } else {
            h.set_size(0);
            b.append_data(&mut h, rel, io::empty())?;
        }
    }
    b.into_inner()?.finish()
}

fn pack_zip(items: &[(PathBuf, PathBuf)], out: &Path, p: &Progress, errs: &mut Vec<String>) -> io::Result<()> {
    use zip::write::SimpleFileOptions;
    let mut z = zip::ZipWriter::new(BufWriter::new(File::create(out)?));
    for (abs, rel) in items {
        if abs == out {
            continue;
        }
        let Some((m, file)) = open_item(abs, errs) else { continue };
        // shortcut: non-UTF-8 names are stored lossily; zip names are strings
        let name = rel.to_string_lossy();
        let mtime = m.modified().ok().map(chrono::DateTime::<Local>::from).map(|d| d.naive_local());
        let mut o = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(m.permissions().mode() & 0o7777)
            .large_file(m.len() >= u32::MAX as u64);
        if let Some(t) = mtime.and_then(|t| zip::DateTime::try_from(t).ok()) {
            o = o.last_modified_time(t);
        }
        if m.file_type().is_symlink() {
            z.add_symlink(name, fs::read_link(abs)?.to_string_lossy(), o).map_err(io::Error::other)?;
        } else if let Some(f) = file {
            p.set_current(name.as_ref());
            z.start_file(name, o).map_err(io::Error::other)?;
            io::copy(&mut Counting { inner: f, p }, &mut z)?;
            p.files.fetch_add(1, Relaxed);
        } else {
            z.add_directory(name, o).map_err(io::Error::other)?;
        }
    }
    let mut w = z.finish().map_err(io::Error::other)?;
    w.flush()?;
    w.into_inner().map_err(|e| e.into_error())?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tmp;

    fn tree(t: &Path) -> PathBuf {
        let src = t.join("proj");
        fs::create_dir_all(src.join("src/deep")).unwrap();
        fs::write(src.join("README"), "read me").unwrap();
        fs::write(src.join("src/deep/x.rs"), "fn main() {}").unwrap();
        symlink("README", src.join("link")).unwrap();
        src
    }

    #[test]
    fn detect_by_extension() {
        assert_eq!(detect("a.TAR.GZ"), Some(Kind::Tar(Comp::Gz)));
        assert_eq!(detect("a.tgz"), Some(Kind::Tar(Comp::Gz)));
        assert_eq!(detect("x.jar"), Some(Kind::Zip));
        assert_eq!(detect("a.gz"), None);
        assert_eq!(detect("a.txt"), None);
    }

    #[test]
    fn pack_index_extract_roundtrip() {
        for ext in ["zip", "tar", "tar.gz", "tar.xz", "tar.zst", "tar.bz2"] {
            let t = tmp(&format!("rt-{ext}"));
            let src = tree(&t);
            let out = t.join(format!("out.{ext}"));
            let errs = pack(&t, std::slice::from_ref(&src), &out, &Progress::default());
            assert!(errs.is_empty(), "{ext}: {errs:?}");

            let ix = Index::read(&out).unwrap();
            let root: Vec<String> = ix.list(Path::new("")).into_iter().map(|e| e.name).collect();
            assert_eq!(root, vec!["proj"], "{ext}");
            let names: Vec<String> = ix.list(Path::new("proj")).into_iter().map(|e| e.name).collect();
            assert_eq!(names, vec!["README", "link", "src"], "{ext}");
            assert!(ix.is_dir(Path::new("proj/src/deep")));

            let dest = t.join("x");
            fs::create_dir(&dest).unwrap();
            let pairs = crate::ops::plan(&[PathBuf::from("proj/src")], &dest, true, false).unwrap();
            let errs = extract(&ix, &pairs, &Progress::default());
            assert!(errs.is_empty(), "{ext}: {errs:?}");
            assert_eq!(fs::read_to_string(dest.join("src/deep/x.rs")).unwrap(), "fn main() {}", "{ext}");
            assert!(!dest.join("README").exists());

            let pairs = vec![(PathBuf::from("proj/README"), t.join("single"))];
            assert!(extract(&ix, &pairs, &Progress::default()).is_empty(), "{ext}");
            assert_eq!(fs::read_to_string(t.join("single")).unwrap(), "read me", "{ext}");

            let pairs = crate::ops::plan(&[PathBuf::from("proj")], &dest, true, false).unwrap();
            assert!(extract(&ix, &pairs, &Progress::default()).is_empty());
            assert_eq!(fs::read_link(dest.join("proj/link")).unwrap(), PathBuf::from("README"), "{ext}");
            fs::remove_dir_all(&t).unwrap();
        }
    }

    /// Run `f` on a thread; it must finish soon after `p` is cancelled.
    fn cancels(p: std::sync::Arc<Progress>, f: impl FnOnce(&Progress) -> Vec<String> + Send + 'static) -> Vec<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        p.cancel.store(true, Relaxed);
        std::thread::spawn(move || tx.send(f(&p)));
        rx.recv_timeout(std::time::Duration::from_secs(20)).expect("cancel ignored")
    }

    #[test]
    fn cancel_ends_pack_and_extract() {
        for ext in ["zip", "tar", "tar.gz", "tar.xz", "tar.zst", "tar.bz2"] {
            let t = tmp(&format!("cancel-{ext}"));
            let (src, out, part) = (tree(&t), t.join(format!("a.{ext}")), t.join(format!("b.{ext}")));
            assert!(pack(&t, std::slice::from_ref(&src), &out, &Progress::default()).is_empty());
            let (t2, part2) = (t.clone(), part.clone());
            let errs = cancels(Default::default(), move |p| pack(&t2, &[src], &part2, p));
            assert_eq!(errs, [CANCELLED], "{ext}");
            assert!(!part.exists());
            let (ix, d) = (Index::read(&out).unwrap(), t.join("x"));
            assert_eq!(cancels(Default::default(), move |p| extract(&ix, &[("proj".into(), d)], p)), [CANCELLED], "{ext}");
            fs::remove_dir_all(&t).unwrap();
        }
    }

    #[test]
    fn pack_reports_what_it_skips() {
        for ext in ["zip", "tar"] {
            let t = tmp(&format!("skips-{ext}"));
            let (src, out) = (tree(&t), t.join(format!("out.{ext}")));
            assert!(std::process::Command::new("mkfifo").arg(src.join("pipe")).status().unwrap().success());
            let locked = src.join("src/deep");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0)).unwrap();
            let root = fs::read_dir(&locked).is_ok(); // root reads everything
            let errs = pack(&t, std::slice::from_ref(&src), &out, &Progress::default());
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(errs.iter().any(|e| e.contains("pipe")), "{ext}: {errs:?}");
            assert!(root || errs.iter().any(|e| e.contains("src/deep")), "{ext}: {errs:?}");
            assert!(Index::read(&out).unwrap().find(Path::new("proj/README")).is_some());
            fs::remove_dir_all(&t).unwrap();
        }
    }

    /// Files whose size isn't what stat said, as with a log that is being written. /proc says 0, /sys says 4096.
    #[test]
    fn changing_files_keep_the_tar_readable() {
        let t = tmp("grow");
        let out = t.join("out.tar");
        let srcs = ["/proc/version", "/sys/devices/system/cpu/online", "/etc/passwd"].map(PathBuf::from);
        if !srcs.iter().all(|s| s.exists()) {
            eprintln!("skipping: no /proc or /sys");
            return fs::remove_dir_all(&t).unwrap();
        }
        let errs = pack(Path::new("/"), &srcs, &out, &Progress::default());
        assert!(errs.len() == 1 && errs[0].contains("shorter"), "{errs:?}");
        let ix = Index::read(&out).unwrap();
        assert_eq!(ix.entries.len(), 3);
        assert!(extract(&ix, &[("etc/passwd".into(), t.join("p"))], &Progress::default()).is_empty());
        assert_eq!(fs::read(t.join("p")).unwrap(), fs::read("/etc/passwd").unwrap());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn odd_zip_links() {
        let t = tmp("ziplinks");
        let out = t.join("l.zip");
        let mut z = zip::ZipWriter::new(File::create(&out).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.add_symlink("bomb", "a".repeat(100_000), o).unwrap();
        z.add_symlink("latin", "cafe", o).unwrap();
        z.finish().unwrap();
        // the zip crate only writes UTF-8 targets: patch one in, with its checksum
        let (old, new) = (&b"cafe"[..], &b"caf\xe9"[..]);
        let crc = |b: &[u8]| {
            let mut c = flate2::Crc::new();
            c.update(b);
            c.sum().to_le_bytes()
        };
        let mut raw = fs::read(&out).unwrap();
        for (a, b) in [(old, new), (&crc(old)[..], &crc(new)[..])] {
            while let Some(i) = raw.windows(4).position(|w| w == a) {
                raw[i..i + 4].copy_from_slice(b);
            }
        }
        fs::write(&out, raw).unwrap();

        let ix = Index::read(&out).unwrap();
        let bomb = ix.find(Path::new("bomb")).unwrap();
        assert!(bomb.special && bomb.link.is_none());
        assert_eq!(ix.find(Path::new("latin")).unwrap().link, Some(PathBuf::from(OsString::from_vec(new.to_vec()))));
        assert_eq!(extract(&ix, &[("bomb".into(), t.join("bomb"))], &Progress::default()).len(), 1);
        assert!(!t.join("bomb").exists());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn rejects_path_traversal() {
        let t = tmp("slip");
        let out = t.join("evil.tar");
        let mut b = tar::Builder::new(File::create(&out).unwrap());
        for name in ["../evil", "/abs", "ok/fine"] {
            let mut h = tar::Header::new_old();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_size(1);
            h.set_mode(0o644);
            h.set_cksum();
            b.append(&h, &b"x"[..]).unwrap();
        }
        b.into_inner().unwrap();
        let ix = Index::read(&out).unwrap();
        assert_eq!(ix.unsafe_skipped, 2);
        assert_eq!(ix.entries.len(), 1);
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn never_writes_through_symlink() {
        let t = tmp("symesc");
        let outside = t.join("outside");
        fs::create_dir(&outside).unwrap();
        let dest = t.join("dest");
        fs::create_dir_all(&dest).unwrap();
        // archive: "a" -> symlink to ../outside, then "a/pwn" file
        let out = t.join("esc.tar");
        let mut b = tar::Builder::new(File::create(&out).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        b.append_link(&mut h, "a", &outside).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        h.set_mode(0o644);
        b.append_data(&mut h, "a/pwn", &b"x"[..]).unwrap();
        b.into_inner().unwrap();

        let ix = Index::read(&out).unwrap();
        let pairs = vec![(PathBuf::from("a"), dest.join("a"))];
        let errs = extract(&ix, &pairs, &Progress::default());
        assert!(!outside.join("pwn").exists());
        assert!(errs.iter().any(|e| e.contains("symlink")), "{errs:?}");
        fs::remove_dir_all(&t).unwrap();
    }
}
