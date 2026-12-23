//! Deskwire for Mac: shows and controls a paired Windows computer.

#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod net;
#[cfg(target_os = "macos")]
mod popup;
#[cfg(target_os = "macos")]
mod video;

#[cfg(target_os = "macos")]
fn main() {
    app::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This program runs on a Mac. Build it there with mac/build.sh.");
}
