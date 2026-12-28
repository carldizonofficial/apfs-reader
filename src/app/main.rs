//! APFS Reader: a window for browsing a Mac drive and copying from it.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod jobs;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
fn main() {
    ui::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("APFS Reader only runs on Windows. The command-line tool is `apfsread`.");
}
