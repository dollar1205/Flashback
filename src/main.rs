#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod audio;
mod av1;
mod cadence;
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
#[cfg(windows)]
mod nvml;
mod pointer;
#[cfg(windows)]
mod probe;
mod remux;
mod ring;
mod spool;
#[cfg(windows)]
mod system;
mod update;
#[cfg(windows)]
mod video;
mod view;
mod voice;
#[cfg(windows)]
fn main() {
    if !update::run_installer() {
        app::run()
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Flashback requires Windows 11 x64. See README.md.");
}
