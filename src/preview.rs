//! Quick view (Ctrl-Q): what's under the active panel's cursor, drawn in place of the other panel.
use crate::archive;
use crate::panel::{Entry, Loc};
use crate::config::pal;
use crate::ui::{human, perms};
use crate::app::App;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::process::Command;
use std::sync::mpsc::Sender;

// shortcut: quick view reads (and scrolls) only this much, F3 views all; raise it if that bites.
const MAX_READ: u64 = 64 * 1024;

/// Lines for the quick view (all of them; the caller scrolls), cached until the target or its
/// mtime/size changes. A new target scrolls back to the top.
pub fn lines(app: &mut App) -> &[Line<'static>] {
    let p = &app.panels[app.active];
    let Some(e) = p.current() else {
        app.preview = None;
        return &[];
    };
    let key = format!("{}|{:?}|{}|{:?}|{}", p.loc.title(), e.os, e.size, e.mtime, app.indexes.len());
    if app.preview.as_ref().is_none_or(|(k, _)| *k != key) {
        let l = build(app, &key);
        app.preview = Some((key, l));
        app.qv_scroll = 0;
    }
    &app.preview.as_ref().expect("just set").1
}

fn build(app: &mut App, key: &str) -> Vec<Line<'static>> {
    let tx = app.bat_tx.clone();
    let p = &app.panels[app.active];
    let e = p.current().expect("checked by caller");
    let mut out = vec![header(e), Line::default()];
    match p.loc.clone() {
        Loc::Archive(ix, inner) => {
            let path = if e.is_up() { inner.parent().unwrap_or(Path::new("")).to_path_buf() } else { inner.join(&e.os) };
            if e.is_dir {
                out.extend(listing(&ix.list(&path)));
            } else if let Some(a) = ix.find(&path) {
                if let Some(t) = &a.link {
                    out.push(Line::styled(format!("symlink -> {}", t.display()), Style::new().fg(pal().teal)));
                }
                out.push(dim("inside an archive: F3 to view, F5 to extract"));
            }
        }
        Loc::Sftp(..) => out.push(dim(if e.is_dir { "remote directory: Enter to open" } else { "remote file: F3 to view, F4 to edit" })),
        Loc::Local(dir) => {
            let path = if e.is_up() { dir.parent().unwrap_or(&dir).to_path_buf() } else { dir.join(&e.os) };
            if e.is_dir {
                match crate::panel::Panel::peek(&path) {
                    Ok(v) => out.extend(listing(&v)),
                    Err(err) => out.push(dim(&err.to_string())),
                }
            } else if archive::detect(&e.name).is_some() {
                match app.index(&path) {
                    Some(ix) => {
                        let files = ix.entries.iter().filter(|e| !e.is_dir).count();
                        out.push(Line::styled(
                            format!("{} files, {} unpacked", files, human(ix.entries.iter().map(|e| e.size).sum())),
                            Style::new().fg(pal().subtext),
                        ));
                        out.push(Line::default());
                        out.extend(listing(&ix.list(Path::new(""))));
                    }
                    None => out.push(dim("reading archive…")),
                }
            } else {
                let text = match file(&path) {
                    Ok(l) => l,
                    Err(err) => {
                        out.push(dim(&err.to_string()));
                        return out;
                    }
                };
                let skip = out.len(); // header lines stay; bat replaces the text lines
                out.extend(text);
                let end = out.len();
                if bat_available() && !out.last().is_some_and(is_hex) {
                    bat(path, skip..end, key.to_string(), tx);
                }
                if e.size > MAX_READ {
                    out.push(dim(&format!("… only the first {} shown: F3 to view all", human(MAX_READ))));
                }
            }
        }
    }
    out
}

fn header(e: &Entry) -> Line<'static> {
    let t: chrono::DateTime<chrono::Local> = e.mtime.into();
    let size = if e.is_dir { String::new() } else { format!("{}  ", human(e.size)) };
    Line::styled(format!("{}  {size}{}", perms(e.mode, e.is_dir), t.format("%Y-%m-%d %H:%M")), Style::new().fg(pal().subtext))
}

fn dim(s: &str) -> Line<'static> {
    Line::styled(s.to_string(), Style::new().fg(pal().overlay))
}

fn listing(entries: &[Entry]) -> Vec<Line<'static>> {
    let mut v: Vec<&Entry> = entries.iter().filter(|e| !e.is_up()).collect();
    v.sort_by_key(|e| (!e.is_dir, e.name.to_lowercase()));
    let mut out = vec![dim(&format!("{} items", v.len()))];
    for e in v {
        out.push(if e.is_dir {
            Line::styled(format!("/{}", e.name), Style::new().fg(pal().blue))
        } else {
            Line::styled(format!(" {:<40} {:>7}", e.name, human(e.size)), Style::new().fg(pal().text))
        });
    }
    out
}

/// Plain text right away; bat's colored version replaces it when ready (see `bat`).
fn file(path: &Path) -> std::io::Result<Vec<Line<'static>>> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other("pipe, socket or device")); // opening one can block forever
    }
    let mut buf = Vec::new();
    File::open(path)?.take(MAX_READ).read_to_end(&mut buf)?;
    if buf.iter().take(8192).any(|&b| b == 0) {
        return Ok(hex(&buf));
    }
    Ok(String::from_utf8_lossy(&buf).lines().map(|l| Line::styled(l.replace('\t', "    "), Style::new().fg(pal().text))).collect())
}

fn is_hex(l: &Line) -> bool {
    l.spans.first().is_some_and(|s| s.content.starts_with("0000"))
}

fn hex(buf: &[u8]) -> Vec<Line<'static>> {
    buf.chunks(16)
        .enumerate()
        .map(|(i, c)| {
            let hexs: String = c.iter().map(|b| format!("{b:02x} ")).collect();
            let ascii: String = c.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' }).collect();
            Line::from(vec![
                Span::styled(format!("{:08x}  ", i * 16), Style::new().fg(pal().overlay)),
                Span::styled(format!("{hexs:<48} "), Style::new().fg(pal().text)),
                Span::styled(ascii, Style::new().fg(pal().subtext)),
            ])
        })
        .collect()
}

pub fn bat_available() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| Command::new("bat").arg("--version").output().is_ok_and(|o| o.status.success()))
}

/// Highlight with the user's own bat (their theme and config) on a thread. The result goes
/// back with the cache key; the main loop swaps it in if the cursor is still on that file.
/// `range` = the plain text lines in the preview that bat's output replaces.
fn bat(path: std::path::PathBuf, range: Range<usize>, key: String, tx: Sender<(String, Range<usize>, Vec<Line<'static>>)>) {
    std::thread::spawn(move || {
        let out = Command::new("bat")
            .args(["--color=always", "--paging=never", "--style=plain", "--wrap=never", "--tabs=4"])
            .arg(format!("--line-range=:{}", range.len().max(1)))
            .arg(&path)
            .env("COLORTERM", "truecolor")
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            let _ = tx.send((key, range, ansi_lines(&String::from_utf8_lossy(&o.stdout))));
        }
    });
}

/// Minimal SGR parser: enough for bat (24-bit/256/16 colors, bold, dim, italic, underline).
pub fn ansi_lines(s: &str) -> Vec<Line<'static>> {
    let mut st = Style::new(); // bat keeps styles open across lines
    s.lines()
        .map(|line| {
            let mut spans = Vec::new();
            let mut rest = line;
            while let Some(i) = rest.find('\x1b') {
                if i > 0 {
                    spans.push(Span::styled(rest[..i].to_string(), st));
                }
                rest = &rest[i + 1..];
                if let Some(r) = rest.strip_prefix('[') {
                    let end = r.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(r.len());
                    if r[end..].starts_with('m') {
                        st = sgr(st, &r[..end]);
                    }
                    rest = &r[(end + 1).min(r.len())..];
                }
            }
            if !rest.is_empty() {
                spans.push(Span::styled(rest.to_string(), st));
            }
            Line::from(spans)
        })
        .collect()
}

fn sgr(mut st: Style, params: &str) -> Style {
    let v: Vec<u8> = params.split(';').map(|x| x.parse().unwrap_or(0)).collect();
    let mut i = 0;
    while i < v.len() {
        match v[i] {
            0 => st = Style::new(),
            1 => st = st.add_modifier(Modifier::BOLD),
            2 => st = st.add_modifier(Modifier::DIM),
            3 => st = st.add_modifier(Modifier::ITALIC),
            4 => st = st.add_modifier(Modifier::UNDERLINED),
            22 => st = st.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => st = st.remove_modifier(Modifier::ITALIC),
            24 => st = st.remove_modifier(Modifier::UNDERLINED),
            39 => st.fg = None,
            n @ 30..=37 => st = st.fg(Color::Indexed(n - 30)),
            n @ 90..=97 => st = st.fg(Color::Indexed(n - 90 + 8)),
            c @ (38 | 48) => {
                let color = match v.get(i + 1) {
                    Some(2) if i + 4 < v.len() => Some((Color::Rgb(v[i + 2], v[i + 3], v[i + 4]), 4)),
                    Some(5) if i + 2 < v.len() => Some((Color::Indexed(v[i + 2]), 2)),
                    _ => None,
                };
                if let Some((col, used)) = color {
                    if c == 38 {
                        st = st.fg(col); // backgrounds ignored: keep the terminal's
                    }
                    i += used;
                }
            }
            _ => {}
        }
        i += 1;
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_dump_layout() {
        let l = hex(&[0, 1, b'A', 0xff]);
        assert_eq!(l.len(), 1);
        let s: String = l[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s.starts_with("00000000  00 01 41 ff"), "{s}");
        assert!(s.ends_with("..A."), "{s}");
    }

    #[test]
    fn parses_bat_ansi() {
        let l = ansi_lines("\x1b[38;2;203;166;247mfn\x1b[0m main\x1b[1;38;5;12m()\x1b[0m\nplain");
        assert_eq!(l.len(), 2);
        let sp = &l[0].spans;
        assert_eq!(sp[0].content, "fn");
        assert_eq!(sp[0].style.fg, Some(Color::Rgb(203, 166, 247)));
        assert_eq!(sp[1].content, " main");
        assert_eq!(sp[1].style.fg, None);
        assert_eq!(sp[2].style.fg, Some(Color::Indexed(12)));
        assert!(sp[2].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(l[1].spans[0].content, "plain");
    }

    #[test]
    fn binary_detected() {
        let t = crate::ops::tmp("pv");
        std::fs::write(t.join("b"), [0u8, 1, 2]).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(t.join("pipe")).status().unwrap().success());
        assert!(file(&t.join("pipe")).is_err()); // and doesn't hang the UI
        let l = file(&t.join("b")).unwrap();
        let s: String = l[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s.starts_with("00000000"));
        std::fs::remove_dir_all(&t).unwrap();
    }
}
