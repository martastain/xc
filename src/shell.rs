use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal::{enable_raw_mode, EnterAlternateScreen};
use ratatui::crossterm::{execute, terminal::disable_raw_mode};
use ratatui::DefaultTerminal;
use std::io::{stdout, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

pub fn shell() -> String {
    env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
}

/// An interactive shell (`-i`, Ctrl-O) makes its own process group the terminal's foreground and
/// doesn't always hand it back (e.g. zsh after "command not found"). Then our next tty read would
/// stop xc with SIGTTIN/SIGTTOU ("suspended (tty output)"). Take the terminal back.
pub fn reclaim_tty() {
    // SAFETY: plain libc calls on stdin; SIGTTOU is ignored only around tcsetpgrp, which a background group needs
    unsafe {
        let old = libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::tcsetpgrp(libc::STDIN_FILENO, libc::getpgrp());
        libc::signal(libc::SIGTTOU, old);
    }
}

pub fn mouse(on: bool) {
    use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
    let _ = if on { execute!(stdout(), EnableMouseCapture) } else { execute!(stdout(), DisableMouseCapture) };
}

/// Leave the TUI, run `f` on the normal screen, come back.
pub fn suspend<T>(term: &mut DefaultTerminal, f: impl FnOnce() -> T) -> T {
    mouse(false);
    ratatui::restore();
    let r = f();
    reclaim_tty();
    let _ = enable_raw_mode();
    let _ = execute!(stdout(), EnterAlternateScreen);
    mouse(true);
    let _ = term.clear();
    r
}

/// Run a command line through $SHELL in `dir`, then wait for a key like mc does.
pub fn run(cmd: &str, dir: &Path) {
    println!("{}$ {cmd}", dir.display());
    let sh = shell();
    let mut c = Command::new(&sh);
    // interactive, so aliases/functions from .zshrc/.bashrc work (~90 ms startup; fish loads its config anyway)
    if matches!(Path::new(&sh).file_name().and_then(|n| n.to_str()), Some("zsh" | "bash")) {
        c.arg("-i");
    }
    c.arg("-c").arg(cmd).current_dir(dir);
    run_and_wait(c);
}

/// Run a prepared command on the normal screen, then wait for a key.
pub fn run_and_wait(mut c: Command) {
    if let Err(e) = c.status() {
        println!("xc: {e}");
    }
    reclaim_tty();
    print!("\n\x1b[2mPress any key to continue...\x1b[0m");
    let _ = stdout().flush();
    let _ = enable_raw_mode();
    loop {
        if let Ok(Event::Key(k)) = event::read()
            && k.kind == KeyEventKind::Press {
                break;
            }
    }
    let _ = disable_raw_mode();
    println!();
}

pub fn open_with(var: &str, fallback: &str, file: &Path, dir: &Path) {
    let prog = env::var(var).unwrap_or_else(|_| fallback.into());
    // $EDITOR may carry args ("nvim -u x"), so let the shell split it
    let _ = Command::new("/bin/sh").arg("-c").arg(format!("{prog} \"$1\"")).arg("sh").arg(file).current_dir(dir).status();
}

/// Exec bit alone isn't enough to run on Enter (media on samba/FAT mounts has it set): only ELF or `#!`.
pub fn is_program(file: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 4];
    // is_file: opening a pipe would block
    file.is_file() && std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut head)).is_ok_and(|_| head == *b"\x7fELF" || head.starts_with(b"#!"))
}

pub fn has_display() -> bool {
    env::var_os("DISPLAY").is_some() || env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Enter on a file: hand it to the desktop's default app (xdg mime associations), don't wait.
pub fn open_detached(file: &Path, dir: &Path) {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let child = Command::new("xdg-open").arg(file).current_dir(dir)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .process_group(0) // own group: our Ctrl-C/quit doesn't take the app down
        .spawn();
    if let Ok(mut c) = child {
        std::thread::spawn(move || c.wait()); // reap; generic xdg-open waits for the app
    }
}

/// Ctrl-O: interactive shell in `dir`. Returns the dir the shell was in when it exited
/// (bash, zsh and fish; other shells just run and the panel stays put).
pub fn subshell(dir: &Path) -> Option<PathBuf> {
    let sh = shell();
    let private = crate::app::TmpDir::new().ok()?; // the shell runs what's in here
    let tmp = &private.0;
    let cwdf = tmp.join("cwd");
    let q = format!("'{}'", cwdf.display()); // shortcut: assumes TMPDIR has no single quote
    let mut cmd = Command::new(&sh);
    cmd.current_dir(dir);
    match Path::new(&sh).file_name()?.to_str()? {
        "bash" => {
            let rc = tmp.join("bashrc");
            fs::write(&rc, format!("[ -f ~/.bashrc ] && . ~/.bashrc\ntrap 'pwd > {q}' EXIT\n")).ok()?;
            cmd.arg("--rcfile").arg(rc);
        }
        "zsh" => {
            // Point ZDOTDIR at our dir, source the user's files from there, add an exit hook.
            // The user's .zshenv may itself move ZDOTDIR (common), so remember where it went.
            let user = env::var("ZDOTDIR").unwrap_or_else(|_| env::var("HOME").unwrap_or_default());
            fs::write(
                tmp.join(".zshenv"),
                "__xc_tmp=$ZDOTDIR; ZDOTDIR=$XC_ZDOTDIR\n\
                 [ -f \"$ZDOTDIR/.zshenv\" ] && . \"$ZDOTDIR/.zshenv\"\n\
                 XC_ZDOTDIR=$ZDOTDIR; ZDOTDIR=$__xc_tmp; unset __xc_tmp\n",
            )
            .ok()?;
            fs::write(
                tmp.join(".zshrc"),
                format!(
                    "ZDOTDIR=$XC_ZDOTDIR\n\
                     [ -f \"$ZDOTDIR/.zshrc\" ] && . \"$ZDOTDIR/.zshrc\"\n\
                     __xc_cwd() {{ pwd >| {q} }}\nzshexit_functions+=(__xc_cwd)\n"
                ),
            )
            .ok()?;
            cmd.env("ZDOTDIR", tmp).env("XC_ZDOTDIR", user);
        }
        "fish" => {
            cmd.arg("-C").arg(format!("function __xc_cwd --on-event fish_exit; pwd > {q}; end"));
        }
        _ => {}
    }
    let _ = cmd.status();
    fs::read_to_string(&cwdf).ok().map(|s| PathBuf::from(s.trim_end_matches('\n')))
}

#[cfg(test)]
mod tests {
    #[test]
    fn program_detection() {
        let d = std::env::temp_dir().join(format!("xc-prog-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for (name, body, want) in [("sh", &b"#!/bin/sh\n"[..], true), ("elf", b"\x7fELF\x02", true), ("mkv", b"\x1aE\xdf\xa3..", false), ("tiny", b"#", false)] {
            std::fs::write(d.join(name), body).unwrap();
            assert_eq!(super::is_program(&d.join(name)), want, "{name}");
        }
        assert!(super::is_program(std::path::Path::new("/bin/sh")));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
