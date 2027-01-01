mod app;
mod archive;
mod config;
mod form;
mod input;
mod jobs;
mod menu;
mod ops;
mod panel;
mod preview;
mod sftp;
mod shell;
mod state;
mod ui;
mod vfs;

fn main() -> std::io::Result<()> {
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("xc {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    app::run()
}
