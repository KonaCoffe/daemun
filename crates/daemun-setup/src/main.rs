//! `daemun-<version>-<arch>-windows-setup.exe`: asks for the settings in Korean or English
//! and installs the MSI it carries (docs/DESIGN.md §14.3).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod raster;
#[cfg(windows)]
mod text;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    // There is no console, so a failure would otherwise close without a word.
    std::panic::set_hook(Box::new(|panic| install::report(&panic.to_string())));
    if let Err(e) = app::run() {
        install::report(&e);
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "daemun-setup is the Windows setup program; on this system use the .deb, .rpm, zip or Docker image"
    );
    std::process::exit(1);
}
