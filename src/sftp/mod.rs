//! Minimal SFTP v3 client over `ssh -s <host> sftp` (or any process speaking SFTP on stdio).
//! One authenticated ssh ControlMaster per host; every Session is a cheap multiplexed channel.
mod host;
mod session;
mod stream;
#[cfg(test)]
mod testing;
mod wire;

#[cfg(test)]
pub use host::{ctl_path, rclone_bin};
pub use host::{parse_remote, rclone_remotes, Host};
pub use session::Session;
pub use wire::Attrs;
