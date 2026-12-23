//! Deskwire host for the terminal, also used by the tests.
//!
//! Usage: deskwire-host [--bind ADDR:PORT] [--fps N] [--pair]

use deskwire_core::PORT;
use deskwire_host::{clip, server::Server};
use std::sync::{Arc, OnceLock};
use windows::Win32::{Foundation::BOOL, System::Console::SetConsoleCtrlHandler};

static SERVER: OnceLock<Arc<Server>> = OnceLock::new();

/// Runs on Ctrl+C or when the terminal closes. Ends the session first, which
/// releases any keys the client was holding, such as that same Ctrl.
unsafe extern "system" fn on_stop(_: u32) -> BOOL {
    if let Some(s) = SERVER.get() {
        s.stop();
    }
    // Windows then ends the program as usual.
    false.into()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (mut bind, mut fps, mut pair) = (format!("0.0.0.0:{PORT}"), 60u32, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--bind" => bind = args.next().ok_or("--bind needs an address")?,
            "--fps" => fps = args.next().ok_or("--fps needs a number")?.parse::<u32>()?.clamp(1, 240),
            "--pair" => pair = true,
            // Handles the clipboard as the service does, for tests.
            "--clipboard-helper" => clip::TEST_HELPER.store(true, std::sync::atomic::Ordering::SeqCst),
            "--clipboard" => return Ok(clip::run_helper()),
            _ => return Err("usage: deskwire-host [--bind ADDR:PORT] [--fps N] [--pair]".into()),
        }
    }
    let server = Server::start(&bind, fps)?;
    let server = SERVER.get_or_init(|| server);
    unsafe { SetConsoleCtrlHandler(Some(on_stop), true)? };
    if pair {
        println!("pairing code (one use, 10 minutes): {}", server.open_pairing());
    } else if !server.has_paired_devices() {
        println!("no devices are paired yet; restart with --pair");
    }
    loop {
        std::thread::park();
    }
}
