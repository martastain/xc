//! Sessions for the tests: a real sftp-server, or canned replies.
use super::session::Session;
use super::wire::*;
use std::fs;
use std::path::Path;
use std::process::Command;

const SERVER: &str = "/usr/lib/openssh/sftp-server";

pub(super) fn session(dir: &Path) -> Option<Session> {
    if !Path::new(SERVER).exists() {
        eprintln!("skipping: no {SERVER}");
        return None;
    }
    let mut c = Command::new(SERVER);
    c.current_dir(dir);
    Some(Session::spawn(c).unwrap())
}

/// A session whose server sends these replies (type, body after the request id), then `dies` or stays silent.
/// Requests are numbered from 1, so replies can be written down in advance.
pub(super) fn canned(dir: &Path, replies: &[(u8, Vec<u8>)], dies: bool) -> Session {
    let mut out = vec![0, 0, 0, 5, VERSION, 0, 0, 0, 3];
    for (i, (ty, body)) in replies.iter().enumerate() {
        put_u32(&mut out, 5 + body.len() as u32);
        out.push(*ty);
        put_u32(&mut out, i as u32 + 1);
        out.extend(body);
    }
    let file = dir.join(format!("replies-{}", fs::read_dir(dir).unwrap().count()));
    fs::write(&file, out).unwrap();
    let mut c = Command::new("sh");
    c.args(["-c", if dies { "cat \"$0\"" } else { "cat \"$0\"; cat >/dev/null" }]).arg(file);
    Session::spawn(c).unwrap()
}

pub(super) fn st(code: u32) -> (u8, Vec<u8>) {
    let mut b = Vec::new();
    put_u32(&mut b, code);
    put_str(&mut b, b"");
    put_str(&mut b, b"");
    (STATUS, b)
}

pub(super) fn handle() -> (u8, Vec<u8>) {
    (HANDLE, vec![0, 0, 0, 1, b'h'])
}
