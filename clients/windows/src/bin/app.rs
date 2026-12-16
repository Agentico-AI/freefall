//! The Freefall app for Windows: no console window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    std::process::exit(freefall_windows::win::app::main());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the Freefall app runs on Windows only");
    std::process::exit(2);
}
