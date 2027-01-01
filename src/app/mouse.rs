//! Mouse: clicks, drags and the wheel, on the panels and in dialogs.
use super::{App, Hit, Mode};
use crate::form;
use crate::panel::SortKey;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::DefaultTerminal;
use std::time::{Duration, Instant};

impl App {
    /// Mouse, panels only: click = cursor (double-click = Enter), right-click/drag = mark (mc),
    /// wheel = move, header click = sort (again = reverse). Shift+drag still selects text in most terminals.
    pub(super) fn mouse(&mut self, m: MouseEvent, term: &mut DefaultTerminal) {
        if matches!(m.kind, MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) {
            self.waiting = None;
        }
        if !matches!(self.mode, Mode::Normal) {
            return self.mouse_dialog(m, term);
        }
        if let (MouseEventKind::Drag(MouseButton::Right), Some(on)) = (m.kind, self.drag_tag) {
            let p = &mut self.panels[self.active];
            let l = p.list_area;
            // past the top/bottom edge: scroll one row at a time, like mc
            let row = if m.row < l.y { p.offset.saturating_sub(1) } else { p.offset + (m.row - l.y).min(l.height) as usize };
            p.cursor = row.min(p.entries.len().saturating_sub(1));
            return p.set_tag(on);
        }
        if let MouseEventKind::Up(_) = m.kind {
            self.drag_tag = None;
        }
        let pos = ratatui::layout::Position::new(m.column, m.row);
        if self.quick_view && self.qv_area.contains(pos) {
            match m.kind {
                MouseEventKind::ScrollDown => self.qv_scroll += 3,
                MouseEventKind::ScrollUp => self.qv_scroll = self.qv_scroll.saturating_sub(3),
                MouseEventKind::Down(_) => self.qv_focus = true,
                _ => {}
            }
            return;
        }
        let Some(i) = (0..2).find(|&i| self.panels[i].area.contains(pos)) else { return };
        if let MouseEventKind::Down(_) = m.kind {
            self.qv_focus = false;
        }
        let p = &mut self.panels[i];
        let l = p.list_area;
        if !l.contains(pos) {
            if let MouseEventKind::Down(_) = m.kind {
                self.active = i;
                if m.row + 1 == l.y {
                    // header: Name | Size (7) | Modified (12), one space between columns
                    let key = match l.right().saturating_sub(m.column) {
                        0..=12 => SortKey::Mtime,
                        13..=20 => SortKey::Size,
                        _ => SortKey::Name,
                    };
                    p.set_sort(key);
                }
            }
            return;
        }
        let row = (m.row - l.y) as usize + p.offset;
        match m.kind {
            MouseEventKind::ScrollDown => p.move_by(3),
            MouseEventKind::ScrollUp => p.move_by(-3),
            MouseEventKind::Down(b) if row < p.entries.len() => {
                self.active = i;
                p.search = None;
                p.cursor = row;
                if b == MouseButton::Right {
                    let on = p.current().is_some_and(|e| !p.tagged.contains(&e.os));
                    p.set_tag(on);
                    self.drag_tag = Some(on);
                } else if b == MouseButton::Left {
                    let dbl = self.last_click.is_some_and(|(t, pi, r)| pi == i && r == row && t.elapsed() < Duration::from_millis(400));
                    self.last_click = if dbl { None } else { Some((Instant::now(), i, row)) };
                    if dbl {
                        self.open(term);
                    }
                }
            }
            MouseEventKind::Down(_) => self.active = i,
            _ => {}
        }
    }

    fn mouse_dialog(&mut self, m: MouseEvent, term: &mut DefaultTerminal) {
        let press = |app: &mut App, code, term: &mut DefaultTerminal| app.key(KeyEvent::new(code, KeyModifiers::NONE), term);
        match m.kind {
            MouseEventKind::ScrollUp => return press(self, KeyCode::Up, term),
            MouseEventKind::ScrollDown => return press(self, KeyCode::Down, term),
            MouseEventKind::Down(MouseButton::Left) => {}
            _ => return,
        }
        let pos = ratatui::layout::Position::new(m.column, m.row);
        let hit = self.hits.iter().find(|(r, _)| r.contains(pos)).copied();
        match hit {
            None => press(self, KeyCode::Esc, term),
            Some((_, Hit::Inside)) => {}
            Some((_, Hit::Key(k))) => press(self, k, term),
            Some((_, Hit::Top(t))) => self.mode = Mode::Menu { top: t, sel: 0 },
            Some((r, Hit::Field(skip))) => {
                if let Mode::Input { text, .. } = &mut self.mode {
                    let col = (m.column - r.x) as usize + skip;
                    text.cur = text.text.char_indices().nth(col).map_or(text.text.len(), |(i, _)| i);
                }
            }
            Some((r, Hit::Item(i, skip))) => {
                if let Mode::Form(mut fm) = std::mem::replace(&mut self.mode, Mode::Normal) {
                    let col = m.column.saturating_sub(r.x) as usize + skip;
                    match fm.click(i, col) {
                        form::Outcome::Stay => self.mode = Mode::Form(fm),
                        form::Outcome::Cancel => {}
                        form::Outcome::Submit => self.submit_form(fm),
                    }
                }
            }
            Some((_, Hit::Row(i))) => {
                match &mut self.mode {
                    Mode::Jobs { sel } => return *sel = i,
                    Mode::Hosts { sel, .. } | Mode::Sort { sel } | Mode::Menu { sel, .. } | Mode::UserMenu { sel } => *sel = i,
                    _ => return,
                }
                press(self, KeyCode::Enter, term)
            }
        }
    }
}
