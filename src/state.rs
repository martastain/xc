//! What xc remembers between runs: UI toggles and recent connections, in $XDG_STATE_HOME/xc.
use crate::app::App;
use std::path::PathBuf;
use std::{env, fs};

/// UI toggles kept across restarts: $XDG_STATE_HOME/xc/state, key=value lines.
fn state_path() -> PathBuf {
    let base = env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("xc/state")
}

/// Last used connections, newest first, one address per line. Own file, rewritten on every connect,
/// so several running xc's don't overwrite each other's entries on exit.
fn recent_path() -> PathBuf {
    state_path().with_file_name("recent")
}

pub fn recent_hosts() -> Vec<String> {
    fs::read_to_string(recent_path()).unwrap_or_default().lines().filter(|l| !l.is_empty()).map(String::from).collect()
}

pub fn remember_host(addr: String) {
    let path = recent_path();
    // best effort, like save_state
    let _ = path.parent().map(fs::create_dir_all);
    let _ = fs::write(path, push_recent(recent_hosts(), addr).join("\n"));
}

fn push_recent(mut list: Vec<String>, addr: String) -> Vec<String> {
    list.retain(|a| *a != addr);
    list.insert(0, addr);
    list.truncate(20);
    list
}

pub fn load_state(app: &mut App) {
    let Ok(text) = fs::read_to_string(state_path()) else { return };
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let on = v.trim() == "1";
        match k.trim() {
            "hidden" => app.panels.iter_mut().for_each(|p| p.show_hidden = on),
            "keybar" => app.show_keybar = on,
            _ => {}
        }
    }
    for p in &mut app.panels {
        if !p.show_hidden {
            p.reload();
        }
    }
}

pub fn save_state(app: &App) {
    let b = |x: bool| x as u8;
    let text = format!("hidden={}\nkeybar={}\n", b(app.panels[0].show_hidden), b(app.show_keybar));
    let path = state_path();
    // best effort: failing to remember a toggle isn't worth an error on exit
    let _ = path.parent().map(fs::create_dir_all);
    let _ = fs::write(path, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_connections() {
        let list = (0..20).map(|i| format!("h{i}")).collect();
        let list = push_recent(list, "h5".into());
        assert_eq!((list.len(), &list[0][..], &list[1][..], &list[19][..]), (20, "h5", "h0", "h19"));
        let list = push_recent(list, "new".into());
        assert_eq!((list.len(), &list[0][..], &list[19][..]), (20, "new", "h18"));
    }
}
