use crate::panel::{Panel, SortKey};
use crate::config::pal;
use crate::app::{App, Hit, Mode};
use chrono::{DateTime, Local};
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Row, Table, Wrap};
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

    draw_dialog(f, app);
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

fn draw_dialog(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    let mut input = None; // text field below the body
    let mut buttons: Vec<(&str, KeyCode, bool)> = Vec::new(); // label, key it sends, focused
    let mut rows: Vec<usize> = Vec::new(); // list item shown on each leading body line, for clicks
    let (title, body, color): (&str, Vec<Line>, Color) = match &app.mode {
        Mode::Normal => return,
        Mode::Menu { top, sel } => return app.hits = draw_menu(f, *top, *sel),
        Mode::Form(fm) => return app.hits = draw_form(f, fm),
        Mode::Hosts { sel, hosts } => {
            // scroll the list so the selection stays visible
            let h = (f.area().height as usize).saturating_sub(10).max(3);
            let off = sel.saturating_sub(h - 1);
            rows = (off..hosts.len().min(off + h)).collect();
            let mut v: Vec<Line> = hosts
                .iter()
                .enumerate()
                .skip(off)
                .take(h)
                .map(|(i, name)| {
                    let st = if i == *sel { Style::new().bg(pal().surface1) } else { Style::new() };
                    let st = if i == 0 { st.fg(pal().overlay) } else { st };
                    Line::styled(format!(" {name}"), st)
                })
                .collect();
            v.push(Line::default());
            v.push(hint("Enter/click connect · type a letter to jump · Esc cancel"));
            (" SFTP link (recent first) ", v, pal().lavender)
        }
        Mode::Input { title, text, .. } => {
            input = Some(text);
            buttons = vec![("OK", KeyCode::Enter, true), ("Cancel", KeyCode::Esc, false)];
            (title, vec![], pal().lavender)
        }
        Mode::Confirm { msg, yes, .. } => {
            buttons = vec![("Yes", KeyCode::Char('y'), *yes), ("No", KeyCode::Char('n'), !*yes)];
            (" Confirm ", msg.lines().map(|l| Line::raw(l.to_string())).collect(), pal().red)
        }
        Mode::Message(msg) => {
            buttons = vec![("OK", KeyCode::Enter, true)];
            (" xc ", msg.lines().map(|l| Line::raw(l.to_string())).collect(), pal().blue)
        }
        Mode::Jobs { sel } => {
            rows = (0..app.jobs.list.len()).collect();
            buttons = vec![("Cancel job", KeyCode::Delete, false), ("Close", KeyCode::Esc, true)];
            let v: Vec<Line> = app
                .jobs
                .list
                .iter()
                .enumerate()
                .map(|(i, j)| Line::styled(j.title.clone(), if i == *sel { Style::new().bg(pal().surface1) } else { Style::new() }))
                .collect();
            (" Jobs ", v, pal().peach)
        }
        Mode::UserMenu { sel } => {
            let items = &crate::config::get().menu;
            rows = (0..items.len()).collect();
            let mut v: Vec<Line> = items
                .iter()
                .enumerate()
                .map(|(i, it)| {
                    let st = if i == *sel { Style::new().bg(pal().surface1) } else { Style::new() };
                    Line::from(vec![Span::styled(format!(" {} ", it.key.unwrap_or(' ')), st.fg(pal().peach)), Span::styled(format!(" {}", it.label), st)])
                })
                .collect();
            v.push(Line::default());
            v.push(hint("key/Enter run · Esc cancel · own items: [[menu]] in config.toml"));
            (" User menu ", v, pal().lavender)
        }
        Mode::Sort { sel } => {
            rows = (0..SORTS.len()).collect();
            let cur = app.panels[app.active].sort;
            let mut v: Vec<Line> = SORTS
                .iter()
                .enumerate()
                .map(|(i, (k, n))| {
                    let st = if i == *sel { Style::new().bg(pal().surface1) } else { Style::new() };
                    Line::styled(format!("{} {n}", if *k == cur { '•' } else { ' ' }), st)
                })
                .collect();
            v.push(Line::default());
            v.push(hint("Enter select (again = reverse)"));
            (" Sort by ", v, pal().lavender)
        }
    };
    let w = (f.area().width.saturating_sub(4)).min(70);
    // body (wrapped), field, blank, buttons
    let body_h = body.iter().map(|l| (l.width() as u16).div_ceil(w.saturating_sub(2).max(1)).max(1)).sum::<u16>();
    let extra = input.is_some() as u16 + if buttons.is_empty() { 0 } else { 2 };
    let h = (body_h + extra + 2).min(f.area().height);
    let area = Rect { x: (f.area().width - w) / 2, y: (f.area().height - h) / 3, width: w, height: h };
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Span::styled(title.to_string(), Style::new().fg(color).add_modifier(Modifier::BOLD)))
        .style(Style::new().bg(pal().mantle).fg(pal().text));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut hits = Vec::new();
    let [body_a, field_a, _, btn_a] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(input.is_some() as u16),
        Constraint::Length(!buttons.is_empty() as u16),
        Constraint::Length(!buttons.is_empty() as u16),
    ])
    .areas(inner);
    f.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), body_a);
    for (li, &item) in rows.iter().enumerate() {
        let r = Rect { y: body_a.y + li as u16, height: 1, ..body_a }.intersection(body_a);
        hits.push((r, Hit::Row(item)));
    }

    if let Some(t) = input {
        let skip = draw_field(f, field_a, t, true);
        hits.push((field_a, Hit::Field(skip)));
    }

    // [ OK ] [ Cancel ], centered; focused one highlighted. Rects are kept for mouse clicks.
    let rects = draw_buttons(f, btn_a, buttons.iter().map(|(l, _, foc)| (*l, *foc)), color);
    hits.extend(rects.into_iter().zip(&buttons).map(|(r, (_, key, _))| (r, Hit::Key(*key))));
    hits.push((area, Hit::Inside));
    app.hits = hits;
}

/// One-line text field that scrolls so the cursor stays visible; returns the chars scrolled off the left.
fn draw_field(f: &mut Frame, a: Rect, t: &crate::input::TextInput, focused: bool) -> usize {
    let fw = a.width.max(1) as usize;
    let skip = (t.col() + 1).saturating_sub(fw);
    let shown: String = t.text.chars().skip(skip).take(fw).collect();
    f.render_widget(Paragraph::new(shown).style(Style::new().fg(pal().text).bg(if focused { pal().surface1 } else { pal().surface0 })), a);
    if focused {
        f.set_cursor_position((a.x + (t.col() - skip) as u16, a.y));
    }
    skip
}

/// mc-style `[ OK ]  [ Cancel ]`, centered in `a`; returns each button's rect (for clicks).
fn draw_buttons<'a>(f: &mut Frame, a: Rect, buttons: impl Iterator<Item = (&'a str, bool)> + Clone, color: Color) -> Vec<Rect> {
    let total = buttons.clone().map(|(l, _)| l.chars().count() as u16 + 6).sum::<u16>().saturating_sub(2);
    let mut x = a.x + a.width.saturating_sub(total) / 2;
    let mut out = Vec::new();
    for (label, focused) in buttons {
        let label = format!("[ {label} ]");
        let r = Rect { x, y: a.y, width: label.chars().count() as u16, height: 1 }.intersection(a);
        let st = if focused { Style::new().fg(pal().crust).bg(color).add_modifier(Modifier::BOLD) } else { Style::new().fg(pal().subtext) };
        f.render_widget(Paragraph::new(label).style(st), r);
        out.push(r);
        x += r.width + 2;
    }
    out
}

/// Multi-field form: notes, labelled text fields, rows of checkboxes, then the buttons on one line.
fn draw_form(f: &mut Frame, fm: &crate::form::Form) -> Vec<(Rect, Hit)> {
    use crate::form::Item;
    // line plan: (item indices on that line, is a field line)
    let mut lines: Vec<(Vec<usize>, bool)> = Vec::new();
    let mut btns = Vec::new();
    for (i, it) in fm.items.iter().enumerate() {
        match it {
            Item::Note(_) => lines.push((vec![i], false)),
            Item::Text { .. } => {
                lines.push((vec![i], false)); // label
                lines.push((vec![i], true));
            }
            Item::Check { row, .. } => match lines.last_mut() {
                Some((v, false)) if matches!(fm.items[v[0]], Item::Check { row: r, .. } if r == *row) => v.push(i),
                _ => lines.push((vec![i], false)),
            },
            Item::Button { .. } => btns.push(i),
        }
    }
    let w = f.area().width.saturating_sub(4).min(70);
    let h = (lines.len() as u16 + 4).min(f.area().height);
    let area = Rect { x: (f.area().width - w) / 2, y: (f.area().height - h) / 3, width: w, height: h };
    f.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(pal().lavender))
        .title(Span::styled(fm.title.clone(), Style::new().fg(pal().lavender).add_modifier(Modifier::BOLD)))
        .style(Style::new().bg(pal().mantle).fg(pal().text));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut hits = Vec::new();
    for (n, (idx, field_line)) in lines.iter().enumerate() {
        let y = inner.y + n as u16;
        if y >= inner.bottom().saturating_sub(2) {
            break;
        }
        let row = Rect { y, height: 1, ..inner };
        let mut x = row.x;
        for &i in idx {
            let focused = fm.focus == i;
            match &fm.items[i] {
                Item::Note(t) => f.render_widget(Paragraph::new(clip_left(t, row.width as usize)).style(Style::new().fg(pal().subtext)), row),
                Item::Text { input, .. } if *field_line => {
                    let skip = draw_field(f, row, input, focused);
                    hits.push((row, Hit::Item(i, skip)));
                }
                Item::Text { label, .. } => f.render_widget(Paragraph::new(label.as_str()).style(Style::new().fg(if focused { pal().lavender } else { pal().text })), row),
                Item::Check { label, on, .. } => {
                    let s = format!("[{}] {label}", if *on { 'x' } else { ' ' });
                    let r = Rect { x, width: s.chars().count() as u16, ..row }.intersection(row);
                    let st = if focused { Style::new().fg(pal().crust).bg(pal().lavender) } else { Style::new().fg(pal().text) };
                    f.render_widget(Paragraph::new(s).style(st), r);
                    hits.push((r, Hit::Item(i, 0)));
                    x += 18; // fixed columns so the rows line up
                }
                Item::Button { .. } => {}
            }
        }
    }
    let btn_row = Rect { y: inner.bottom().saturating_sub(1), height: 1, ..inner };
    let labels = btns.iter().map(|&i| match &fm.items[i] {
        Item::Button { label, .. } => (*label, fm.focus == i),
        _ => ("", false),
    });
    for (r, &i) in draw_buttons(f, btn_row, labels, pal().lavender).into_iter().zip(&btns) {
        hits.push((r, Hit::Item(i, 0)));
    }
    hits.push((area, Hit::Inside));
    hits
}

/// Returns the click targets: titles on the bar, items in the dropdown.
fn draw_menu(f: &mut Frame, top: usize, sel: usize) -> Vec<(Rect, Hit)> {
    let mut hits = Vec::new();
    use crate::menu::{items, TITLES};
    let bar = Rect { height: 1, ..f.area() };
    f.render_widget(Clear, bar);
    let mut spans = vec![Span::styled("  ", Style::new().bg(pal().surface0))];
    let mut x = 2u16;
    let mut drop_x = 2u16;
    for (i, t) in TITLES.iter().enumerate() {
        if i == top {
            drop_x = x;
        }
        let st = if i == top { Style::new().fg(pal().crust).bg(pal().lavender) } else { Style::new().fg(pal().text).bg(pal().surface0) };
        hits.push((Rect { x, y: 0, width: t.len() as u16 + 2, height: 1 }.intersection(bar), Hit::Top(i)));
        spans.push(Span::styled(format!(" {t} "), st));
        spans.push(Span::styled("   ", Style::new().bg(pal().surface0)));
        x += t.len() as u16 + 5;
    }
    f.render_widget(Line::from(spans).style(Style::new().bg(pal().surface0)), bar);

    let list = items(top);
    let w = list.iter().map(|it| it.label.chars().count() + it.key.len() + 4).max().unwrap_or(10) as u16 + 2;
    let area = Rect { x: drop_x.min(f.area().width.saturating_sub(w)), y: 1, width: w.min(f.area().width), height: (list.len() as u16 + 2).min(f.area().height - 1) };
    f.render_widget(Clear, area);
    let inner_w = w.saturating_sub(2) as usize;
    let lines: Vec<Line> = list
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let pad = inner_w.saturating_sub(it.label.chars().count() + it.key.len() + 2);
            let bg = if i == sel { pal().surface1 } else { pal().mantle };
            Line::from(vec![
                Span::styled(format!(" {}{}", it.label, " ".repeat(pad)), Style::new().fg(pal().text).bg(bg)),
                Span::styled(format!("{} ", it.key), Style::new().fg(pal().overlay).bg(bg)),
            ])
        })
        .collect();
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(Style::new().fg(pal().lavender)).style(Style::new().bg(pal().mantle));
    f.render_widget(Paragraph::new(lines).block(block), area);
    for i in 0..list.len() {
        let r = Rect { x: area.x + 1, y: area.y + 1 + i as u16, width: area.width.saturating_sub(2), height: 1 }.intersection(area);
        hits.push((r, Hit::Row(i)));
    }
    hits.push((bar, Hit::Inside));
    hits.push((area, Hit::Inside));
    hits
}

fn hint(s: &str) -> Line<'static> {
    Line::styled(s.to_string(), Style::new().fg(pal().overlay))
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
