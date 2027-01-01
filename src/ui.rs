mod dialog;

use crate::panel::{Panel, SortKey};
use crate::config::pal;
use crate::app::{App, Mode};
use chrono::{DateTime, Local};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Row, Table};
use ratatui::Frame;
use std::path::Path;

pub const SORTS: [(SortKey, &str); 4] =
    [(SortKey::Name, "Name"), (SortKey::Ext, "Extension"), (SortKey::Mtime, "Modify time"), (SortKey::Size, "Size")];

pub fn draw(f: &mut Frame, app: &mut App) {
    let njobs = app.jobs.list.len().min(3) as u16;
    let [main, jobs, cmd, keys] =
        Layout::vertical([Constraint::Min(5), Constraint::Length(njobs), Constraint::Length(1), Constraint::Length(app.show_keybar as u16)])
            .areas(f.area());
    let halves: [Rect; 2] = Layout::horizontal([Constraint::Ratio(1, 2), Constraint::Ratio(1, 2)]).areas(main);
    let active = app.active;
    for (i, area) in halves.into_iter().enumerate() {
        if app.quick_view && i != active {
            app.panels[i].list_area = Rect::default();
            app.panels[i].area = Rect::default();
            draw_quick_view(f, area, app);
        } else {
            let pending = app.pending_enter.as_ref().is_some_and(|(p, _)| *p == i);
            draw_panel(f, area, &mut app.panels[i], i == active, pending);
        }
    }
    draw_jobs(f, jobs, app);

    // command line
    let loc = &app.panels[active].loc;
    let prompt = if loc.is_remote() { format!("{}$ ", loc.title()) } else { format!("{}$ ", tilde(&loc.shell_dir())) };
    let x = cmd.x + (prompt.chars().count() + app.cmd.col()) as u16;
    f.render_widget(Line::from(vec![Span::styled(prompt, Style::new().fg(pal().green)), Span::styled(&app.cmd.text, Style::new().fg(pal().text))]), cmd);
    if matches!(app.mode, Mode::Normal) && app.panels[active].search.is_none() {
        f.set_cursor_position((x.min(cmd.right().saturating_sub(1)), cmd.y));
    }

    // key bar
    let labels = ["Help", "Menu", "View", "Edit", "Copy", "RenMov", "Mkdir", "Delete", "PullDn", "Quit"];
    let w = keys.width / 10;
    for (i, lab) in labels.iter().enumerate() {
        let n = format!("{}", i + 1);
        let area = Rect { x: keys.x + w * i as u16, width: if i == 9 { keys.width - w * 9 } else { w }, ..keys };
        let pad = (area.width as usize).saturating_sub(n.len());
        f.render_widget(
            Line::from(vec![
                Span::styled(n, Style::new().fg(pal().text)),
                Span::styled(format!("{lab:<pad$}"), Style::new().fg(pal().crust).bg(pal().blue)),
            ]),
            area,
        );
    }

    dialog::draw_dialog(f, app);
}

/// Tab focuses it (lavender title, like an active panel); keys then scroll it.
fn draw_quick_view(f: &mut Frame, area: Rect, app: &mut App) {
    let focus = app.qv_focus;
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(if focus { pal().lavender } else { pal().overlay }))
        .title(Span::styled(
            " Quick view ",
            if focus { Style::new().fg(pal().crust).bg(pal().lavender) } else { Style::new().fg(pal().subtext) },
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.qv_area = area;
    let h = inner.height as usize;
    let len = crate::preview::lines(app).len(); // a new file resets qv_scroll
    app.qv_scroll = app.qv_scroll.min(len.saturating_sub(h));
    let lines = app.preview.as_ref().map_or(&[][..], |(_, l)| &l[app.qv_scroll..]);
    f.render_widget(Paragraph::new(lines.iter().take(h).cloned().collect::<Vec<_>>()), inner);
}

fn draw_jobs(f: &mut Frame, area: Rect, app: &App) {
    use std::sync::atomic::Ordering::Relaxed;
    for (i, j) in app.jobs.list.iter().take(area.height as usize).enumerate() {
        let (done, total, files) = (j.p.bytes.load(Relaxed), j.p.total.load(Relaxed), j.p.files.load(Relaxed));
        let cur = j.p.current.lock().map(|c| c.clone()).unwrap_or_default();
        let progress = if let Some(pct) = (done.min(total) * 100).checked_div(total) {
            let pct = pct as usize;
            let bar: String = (0..20).map(|k| if k * 5 < pct { '█' } else { '░' }).collect();
            format!("{bar} {pct:>3}%  {}/{}", human(done), human(total))
        } else {
            format!("{files} files")
        };
        let cancelling = if j.p.cancelled() { "  (cancelling…)" } else { "" };
        let line = Line::from(vec![
            Span::styled(format!(" {:<24} ", clip_left(&j.title, 24)), Style::new().fg(pal().crust).bg(pal().peach)),
            Span::styled(format!(" {progress}  "), Style::new().fg(pal().peach)),
            Span::styled(format!("{cur}{cancelling}"), Style::new().fg(pal().subtext)),
        ]);
        f.render_widget(line, Rect { y: area.y + i as u16, height: 1, ..area });
    }
}

fn draw_panel(f: &mut Frame, area: Rect, p: &mut Panel, active: bool, pending: bool) {
    let border = if active { pal().lavender } else { pal().overlay };
    let max = area.width.saturating_sub(6) as usize;
    // remote: always keep "host:" visible, clip the path
    let title = match (&p.loc, p.loc.title().split_once(':')) {
        (crate::panel::Loc::Sftp(..), Some((host, path))) => format!("{host}:{}", clip_left(path, max.saturating_sub(host.len() + 1))),
        _ => clip_left(&p.loc.title(), max),
    };
    let title = if p.loading.is_some() { format!("{} {title}", spinner()) } else { title };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
        .title(Span::styled(format!(" {title} "), if active { Style::new().fg(pal().crust).bg(pal().lavender) } else { Style::new().fg(pal().subtext) }));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let [head, list, sep, status] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(inner);

    // keep the cursor on screen
    let h = list.height as usize;
    p.height = h.max(1);
    p.list_area = list;
    p.area = area;
    if p.cursor < p.offset {
        p.offset = p.cursor;
    } else if p.cursor >= p.offset + h {
        p.offset = p.cursor + 1 - h;
    }

    let widths = [Constraint::Fill(1), Constraint::Length(7), Constraint::Length(12)];
    let arrow = if p.reverse { "↑" } else { "↓" };
    let hdr = |k: SortKey, s: &str| if p.sort == k { format!("{s}{arrow}") } else { s.to_string() };
    let hstyle = Style::new().fg(pal().peach).add_modifier(Modifier::BOLD);
    let header_name = if p.sort == SortKey::Ext { hdr(SortKey::Ext, "Name (ext)") } else { hdr(SortKey::Name, "Name") };
    f.render_widget(
        Table::new([Row::new([header_name, hdr(SortKey::Size, "Size"), hdr(SortKey::Mtime, "Modified")])], widths).style(hstyle),
        head,
    );

    let now = Local::now();
    let rows = p.entries.iter().enumerate().skip(p.offset).take(h).map(|(i, e)| {
        let tagged = p.tagged.contains(&e.os);
        let (mark, fg) = match () {
            _ if e.is_up() => (' ', pal().blue),
            _ if e.is_link && e.is_dir => ('~', pal().teal),
            _ if e.is_link => ('@', pal().teal),
            _ if e.is_dir => ('/', pal().blue),
            _ if e.is_exec() => ('*', pal().green),
            _ => (' ', pal().text),
        };
        let mut st = Style::new().fg(if tagged { pal().yellow } else { fg });
        if e.is_dir || tagged {
            st = st.add_modifier(Modifier::BOLD);
        }
        if p.loading.is_some() {
            st = st.add_modifier(Modifier::DIM); // stale listing until the new one arrives
        }
        if i == p.cursor && active {
            st = st.bg(pal().surface1);
        }
        let size = if e.is_up() { "UP--DIR".into() } else if p.measuring.contains(&e.os) { spinner().into() } else { p.size_of(e).map_or("<DIR>".into(), human) };
        let time = if e.is_up() {
            String::new()
        } else {
            let t: DateTime<Local> = e.mtime.into();
            if (now - t).num_days().abs() < 180 { t.format("%b %e %H:%M") } else { t.format("%b %e  %Y") }.to_string()
        };
        Row::new([format!("{mark}{}", e.name), format!("{size:>7}"), time]).style(st)
    });
    f.render_widget(Table::new(rows, widths), list);
    f.render_widget(Paragraph::new("─".repeat(sep.width as usize)).style(Style::new().fg(pal().surface0)), sep);

    let line = if pending {
        Line::styled("reading archive…", Style::new().fg(pal().peach))
    } else if let Some(t) = &p.loading {
        Line::styled(format!("{} loading {}", spinner(), clip_left(t, status.width.saturating_sub(12) as usize)), Style::new().fg(pal().peach))
    } else if let Some(s) = &p.search {
        Line::styled(format!("search: {s}"), Style::new().fg(pal().yellow))
    } else if !p.tagged.is_empty() {
        Line::styled(format!("{} selected, {}", p.tagged.len(), human(p.tagged_size())), Style::new().fg(pal().yellow))
    } else if let Some(e) = p.current().filter(|e| !e.is_up()) {
        let link = if e.is_link && matches!(p.loc, crate::panel::Loc::Local(_)) {
            std::fs::read_link(p.loc.child(&e.os)).map(|t| format!(" -> {}", t.display())).unwrap_or_default()
        } else {
            String::new()
        };
        Line::styled(format!("{} {} {}{link}", perms(e.mode, e.is_dir), e.size, e.name), Style::new().fg(pal().subtext))
    } else {
        Line::default()
    };
    f.render_widget(line, status);
}

pub fn tilde(p: &Path) -> String {
    let s = p.display().to_string();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && (s == h || s.starts_with(&format!("{h}/"))) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

fn clip_left(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max { s.to_string() } else { format!("…{}", s.chars().skip(n - max + 1).collect::<String>()) }
}

pub fn human(n: u64) -> String {
    if n < 10_000 {
        return n.to_string();
    }
    let mut f = n as f64;
    for u in ["K", "M", "G", "T", "P"] {
        f /= 1024.0;
        if f < 1000.0 {
            return if f < 10.0 { format!("{f:.1}{u}") } else { format!("{f:.0}{u}") };
        }
    }
    format!("{f:.0}E")
}

pub fn perms(mode: u32, dir: bool) -> String {
    let mut s = String::from(if dir { "d" } else { "-" });
    for shift in [6, 3, 0] {
        let b = (mode >> shift) & 7;
        s.push(if b & 4 != 0 { 'r' } else { '-' });
        s.push(if b & 2 != 0 { 'w' } else { '-' });
        s.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn human_sizes() {
        assert_eq!(super::human(999), "999");
        assert_eq!(super::human(12_345), "12K");
        assert_eq!(super::human(5 * 1024 * 1024), "5.0M");
    }
}

fn spinner() -> char {
    const F: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    F[(ms / 100 % 10) as usize]
}
