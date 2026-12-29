#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod audio;
mod av1;
mod clips;
mod config;
mod container;
mod diagnostics;
#[cfg(windows)]
mod engine;
#[cfg(windows)]
mod games;
#[cfg(windows)]
mod library_ui;
mod mkv;
mod mp4;
mod nv_status;
mod pointer;
#[cfg(windows)]
mod probe;
mod remux;
mod ring;
#[cfg(windows)]
mod system;
mod update;
#[cfg(windows)]
mod video;
mod view;
mod voice;
#[cfg(windows)]
fn main() {
    app::run()
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Flashback requires Windows 11 x64. See README.md.");
}
