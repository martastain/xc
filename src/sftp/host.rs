//! Hosts: ssh (one ControlMaster each) and rclone remotes, and the addresses people type for them.
use super::session::Session;
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub fn ssh_bin() -> String {
    std::env::var("XC_SSH").unwrap_or_else(|_| "ssh".into())
}

pub fn rclone_bin() -> String {
    std::env::var("XC_RCLONE").unwrap_or_else(|_| "rclone".into())
}

/// Names from `rclone listremotes`, without the trailing ':'. Empty if rclone isn't installed.
pub fn rclone_remotes() -> Vec<String> {
    let out = Command::new(rclone_bin()).arg("listremotes").stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    text.lines().filter_map(|l| l.trim().strip_suffix(':')).map(String::from).collect()
}

pub fn ctl_path() -> String {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
    format!("{dir}/xc-%C")
}

pub struct Host {
    pub dest: String, // [user@]host, may be a ~/.ssh/config alias
    pub port: Option<u16>,
    pub rclone: bool, // dest is an rclone remote, served by `rclone serve sftp --stdio`
    ui: Mutex<Option<Session>>, // session for listing and small ops from the UI side
}

impl Host {
    pub fn new(dest: String, port: Option<u16>) -> Host {
        Host { dest, port, rclone: false, ui: Mutex::new(None) }
    }

    pub fn rclone(remote: String) -> Host {
        Host { dest: remote, port: None, rclone: true, ui: Mutex::new(None) }
    }

    pub fn label(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.dest),
            None => self.dest.clone(),
        }
    }

    /// What to type to connect here again (home dir); same form as the F9 host list entries.
    pub fn address(&self) -> String {
        match self.port {
            Some(p) => format!("sftp://{}:{p}", self.dest),
            None if self.rclone && !self.dest.contains(':') => format!("{}:", self.dest),
            None => self.dest.clone(), // host, or remote:bucket
        }
    }

    pub fn ssh(&self) -> Command {
        let mut c = Command::new(ssh_bin());
        c.arg("-o").arg(format!("ControlPath={}", ctl_path()));
        if let Some(p) = self.port {
            c.arg("-p").arg(p.to_string());
        }
        c
    }

    pub fn master_alive(&self) -> bool {
        if self.rclone {
            return true; // no master: each session is its own rclone process
        }
        let mut c = self.ssh();
        c.args(["-O", "check", "--"]).arg(&self.dest);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// Start the ControlMaster. `batch`: no prompts, errors come back as text. Otherwise ssh talks to
    /// the real terminal (the caller suspends the TUI) so the user can answer password/host-key prompts.
    pub fn start_master(&self, batch: bool) -> io::Result<()> {
        let mut c = self.ssh();
        c.args(["-o", "ControlMaster=yes", "-o", "ControlPersist=10m", "-N", "-f"]);
        // -f leaves a daemon holding our stderr; a pipe would never hit EOF, so use a file
        let tmp = crate::app::TmpDir::new()?;
        let errf = tmp.0.join("err");
        if batch {
            c.args(["-o", "BatchMode=yes"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(File::create(&errf)?);
        }
        c.arg("--").arg(&self.dest);
        let ok = c.status()?.success();
        let err = std::fs::read_to_string(&errf).unwrap_or_default();
        if ok {
            Ok(())
        } else {
            let msg = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("ssh failed").to_string();
            Err(io::Error::other(msg))
        }
    }

    pub fn session(&self) -> io::Result<Session> {
        if self.rclone {
            let mut c = Command::new(rclone_bin());
            // remote names can't contain '/' or ':', so anything that does is already an rclone path (tests use "/")
            let spec = if self.dest.contains(['/', ':']) { self.dest.clone() } else { format!("{}:", self.dest) };
            // no dir cache: our jobs run in other rclone processes, the UI session must see their changes
            // --timeout: rclone drops a stalled HTTP connection and retries on a new one, well before our REPLY_TIMEOUT
            c.args(["serve", "sftp", "--stdio", "--dir-cache-time", "0s", "--timeout", "20s", "--contimeout", "10s"]).arg(spec);
            return Session::spawn(c);
        }
        let mut c = self.ssh();
        c.args(["-o", "ControlMaster=no", "-o", "BatchMode=yes", "-s", "--"]).arg(&self.dest).arg("sftp");
        Session::spawn(c)
    }

    /// Run `f` on the UI session, (re)connecting it as needed.
    pub fn with_ui<T>(&self, f: impl FnOnce(&mut Session) -> io::Result<T>) -> io::Result<T> {
        let mut g = self.ui.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(self.session()?);
        }
        let r = f(g.as_mut().expect("just set"));
        if let Err(e) = &r
            && matches!(e.kind(), io::ErrorKind::ConnectionAborted | io::ErrorKind::BrokenPipe | io::ErrorKind::InvalidData | io::ErrorKind::TimedOut)
        {
            *g = None; // reconnect next time
        }
        r
    }

    /// `ssh -t host 'cd <dir> || exit; <cmd>'` (cmd None = login shell).
    pub fn remote_cmd(&self, dir: &Path, cmd: Option<&str>) -> Command {
        let q = format!("'{}'", dir.display().to_string().replace('\'', r"'\''"));
        let run = match cmd {
            Some(c) => format!("cd {q} || exit; {c}"), // not &&: in `a; b` only a would depend on it,
            None => format!("cd {q} && exec \"${{SHELL:-/bin/sh}}\" -l"),
        };
        let mut c = self.ssh();
        c.args(["-t", "-q", "-o", "ControlMaster=no", "--"]).arg(&self.dest).arg(run);
        c
    }
}

/// `sftp://[user@]host[:port][/path]` or `[user@]host:path`. Path "" means the remote home.
pub fn parse_remote(s: &str) -> Option<(String, Option<u16>, String)> {
    if let Some(rest) = s.strip_prefix("sftp://") {
        let (auth, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        let path = if path.is_empty() { String::new() } else { format!("/{path}") };
        let (dest, port) = match auth.rsplit_once(':') {
            Some((d, p)) if p.parse::<u16>().is_ok() => (d, p.parse().ok()),
            _ => (auth, None),
        };
        return (!dest.is_empty()).then(|| (dest.to_string(), port, path));
    }
    let (dest, path) = s.split_once(':')?;
    let host = dest.rsplit('@').next().unwrap_or(dest);
    let ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) && !dest.starts_with('-');
    ok.then(|| (dest.to_string(), None, path.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tmp;
    use crate::sftp::testing::*;
    use std::fs;

    #[test]
    fn parses_addresses() {
        assert_eq!(parse_remote("blue:"), Some(("blue".into(), None, "".into())));
        assert_eq!(parse_remote("me@blue.ext:/var/log"), Some(("me@blue.ext".into(), None, "/var/log".into())));
        assert_eq!(parse_remote("sftp://me@h:2222/srv"), Some(("me@h".into(), Some(2222), "/srv".into())));
        assert_eq!(parse_remote("sftp://h"), Some(("h".into(), None, "".into())));
        assert_eq!(parse_remote("/abs/path"), None);
        assert_eq!(parse_remote("-oProxyCommand=x:y"), None);
        assert_eq!(parse_remote("my file.txt"), None);
    }

    #[test]
    fn host_address_reconnects() {
        assert_eq!(Host::new("me@h".into(), None).address(), "me@h");
        assert_eq!(parse_remote(&Host::new("me@h".into(), Some(2222)).address()), Some(("me@h".into(), Some(2222), "".into())));
        assert_eq!(parse_remote(&Host::rclone("s3".into()).address()), Some(("s3".into(), None, "".into())));
        assert_eq!(parse_remote(&Host::rclone("s3:bkt".into()).address()), Some(("s3".into(), None, "bkt".into())));
    }

    #[test]
    fn dead_connection_is_not_a_missing_file() {
        use crate::vfs::Endpoint;
        let t = tmp("dead");
        let look = |s: Session| {
            let mut h = Host::new("h".into(), None);
            h.ui = Mutex::new(Some(s));
            Endpoint::Sftp(h.into()).lookup(Path::new("/f"), false)
        };
        assert!(look(canned(&t, &[st(2)], false)).unwrap().is_none());
        assert!(look(canned(&t, &[st(3)], false)).is_err()); // permission denied
        assert!(look(canned(&t, &[], true)).is_err());
        assert!(Endpoint::Local.lookup(&t.join("nope/x"), true).unwrap().is_none());
        fs::remove_dir_all(&t).unwrap();
    }

    #[test]
    fn remote_command_needs_its_dir() {
        let t = tmp("rcmd");
        fs::write(t.join("keep"), "x").unwrap();
        let run = |dir: &Path| {
            let c = Host::new("h".into(), None).remote_cmd(dir, Some("true; rm keep"));
            let line = c.get_args().last().unwrap().to_os_string();
            Command::new("sh").arg("-c").arg(line).current_dir(&t).stderr(Stdio::null()).status().unwrap().success()
        };
        assert!(!run(&t.join("gone")));
        assert!(t.join("keep").exists());
        assert!(run(&t));
        assert!(!t.join("keep").exists());
        fs::remove_dir_all(&t).unwrap();
    }
}
