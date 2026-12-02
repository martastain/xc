//! Quick view (Ctrl-Q): what's under the active panel's cursor, drawn in place of the other panel.
use crate::archive;
use crate::panel::{Entry, Loc};
use crate::ui::{human, perms, BLUE, OVERLAY, SUBTEXT, TEAL, TEXT};
use crate::App;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

const MAX_READ: u64 = 64 * 1024;

/// Lines for the quick view, cached until the target, its mtime/size or the height changes.
pub fn lines(app: &mut App, h: usize) -> Vec<Line<'static>> {
    let p = &app.panels[app.active];
    let Some(e) = p.current() else { return Vec::new() };
    let key = format!("{}|{:?}|{}|{:?}|{h}|{}", p.loc.title(), e.os, e.size, e.mtime, app.indexes.len());
    if let Some((k, l)) = &app.preview
        && *k == key
    {
        return l.clone();
    }
    let l = build(app, h);
    app.preview = Some((key, l.clone()));
    l
}

fn build(app: &mut App, h: usize) -> Vec<Line<'static>> {
    let p = &app.panels[app.active];
    let e = p.current().expect("checked by caller");
    let mut out = vec![header(e), Line::default()];
    let h = h.saturating_sub(2);
    match p.loc.clone() {
        Loc::Archive(ix, inner) => {
            let path = if e.is_up() { inner.parent().unwrap_or(Path::new("")).to_path_buf() } else { inner.join(&e.os) };
            if e.is_dir {
                out.extend(listing(&ix.list(&path), h));
            } else if let Some(a) = ix.find(&path) {
                if let Some(t) = &a.link {
                    out.push(Line::styled(format!("symlink -> {}", t.display()), Style::new().fg(TEAL)));
                }
                out.push(dim("inside an archive: F3 to view, F5 to extract"));
            }
        }
        Loc::Local(dir) => {
            let path = if e.is_up() { dir.parent().unwrap_or(&dir).to_path_buf() } else { dir.join(&e.os) };
            if e.is_dir {
                match crate::panel::Panel::peek(&path) {
                    Ok(v) => out.extend(listing(&v, h)),
                    Err(err) => out.push(dim(&err.to_string())),
                }
            } else if archive::detect(&e.name).is_some() {
                match app.index(&path) {
                    Some(ix) => {
                        let files = ix.entries.iter().filter(|e| !e.is_dir).count();
                        out.push(Line::styled(
                            format!("{} files, {} unpacked", files, human(ix.entries.iter().map(|e| e.size).sum())),
                            Style::new().fg(SUBTEXT),
                        ));
                        out.push(Line::default());
                        out.extend(listing(&ix.list(Path::new("")), h.saturating_sub(2)));
                    }
                    None => out.push(dim("reading archive…")),
                }
            } else {
                out.extend(file(&path, &e.name, h));
            }
        }
    }
    out
}

fn header(e: &Entry) -> Line<'static> {
    let t: chrono::DateTime<chrono::Local> = e.mtime.into();
    let size = if e.is_dir { String::new() } else { format!("{}  ", human(e.size)) };
    Line::styled(format!("{}  {size}{}", perms(e.mode, e.is_dir), t.format("%Y-%m-%d %H:%M")), Style::new().fg(SUBTEXT))
}

fn dim(s: &str) -> Line<'static> {
    Line::styled(s.to_string(), Style::new().fg(OVERLAY))
}

fn listing(entries: &[Entry], h: usize) -> Vec<Line<'static>> {
    let mut v: Vec<&Entry> = entries.iter().filter(|e| !e.is_up()).collect();
    v.sort_by_key(|e| (!e.is_dir, e.name.to_lowercase()));
    let mut out = vec![dim(&format!("{} items", v.len()))];
    for e in v.iter().take(h.saturating_sub(1)) {
        out.push(if e.is_dir {
            Line::styled(format!("/{}", e.name), Style::new().fg(BLUE))
        } else {
            Line::styled(format!(" {:<40} {:>7}", e.name, human(e.size)), Style::new().fg(TEXT))
        });
    }
    out
}

fn file(path: &Path, name: &str, h: usize) -> Vec<Line<'static>> {
    let mut buf = Vec::new();
    if let Err(e) = File::open(path).and_then(|f| f.take(MAX_READ).read_to_end(&mut buf)) {
        return vec![dim(&e.to_string())];
    }
    if buf.iter().take(8192).any(|&b| b == 0) {
        return hex(&buf, h);
    }
    highlight(&String::from_utf8_lossy(&buf), name, h)
}

fn hex(buf: &[u8], h: usize) -> Vec<Line<'static>> {
    buf.chunks(16)
        .take(h)
        .enumerate()
        .map(|(i, c)| {
            let hexs: String = c.iter().map(|b| format!("{b:02x} ")).collect();
            let ascii: String = c.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' }).collect();
            Line::from(vec![
                Span::styled(format!("{:08x}  ", i * 16), Style::new().fg(OVERLAY)),
                Span::styled(format!("{hexs:<48} "), Style::new().fg(TEXT)),
                Span::styled(ascii, Style::new().fg(SUBTEXT)),
            ])
        })
        .collect()
}

fn syntax() -> &'static (SyntaxSet, Theme) {
    static S: OnceLock<(SyntaxSet, Theme)> = OnceLock::new();
    S.get_or_init(|| {
        let mut themes = ThemeSet::load_defaults().themes;
        (SyntaxSet::load_defaults_newlines(), themes.remove("base16-mocha.dark").expect("bundled theme"))
    })
}

fn highlight(text: &str, name: &str, h: usize) -> Vec<Line<'static>> {
    let (ss, theme) = syntax();
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or(name);
    let first = text.lines().next().unwrap_or("");
    let syn = ss
        .find_syntax_by_extension(ext)
        .or_else(|| ss.find_syntax_by_first_line(first))
        .unwrap_or_else(|| ss.find_syntax_plain_text());
    let mut hl = HighlightLines::new(syn, theme);
    LinesWithEndings::from(text)
        .take(h)
        .map(|line| match hl.highlight_line(line, ss) {
            Ok(ranges) => Line::from(
                ranges
                    .into_iter()
                    .map(|(st, s)| {
                        let c = st.foreground;
                        Span::styled(s.trim_end_matches(['\n', '\r']).replace('\t', "    "), Style::new().fg(Color::Rgb(c.r, c.g, c.b)))
                    })
                    .collect::<Vec<_>>(),
            ),
            Err(_) => Line::raw(line.trim_end().replace('\t', "    ")),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_dump_layout() {
        let l = hex(&[0, 1, b'A', 0xff], 10);
        assert_eq!(l.len(), 1);
        let s: String = l[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s.starts_with("00000000  00 01 41 ff"), "{s}");
        assert!(s.ends_with("..A."), "{s}");
    }

    #[test]
    fn highlights_rust() {
        let l = highlight("fn main() {\n\tlet x = 1;\n}\n", "main.rs", 10);
        assert_eq!(l.len(), 3);
        assert!(l[0].spans.len() > 1, "expected several colored spans");
        let s: String = l[1].spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(s, "    let x = 1;");
    }

    #[test]
    fn binary_detected() {
        let t = crate::ops::tmp("pv");
        std::fs::write(t.join("b"), [0u8, 1, 2]).unwrap();
        let l = file(&t.join("b"), "b", 5);
        let s: String = l[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(s.starts_with("00000000"));
        std::fs::remove_dir_all(&t).unwrap();
    }
}
