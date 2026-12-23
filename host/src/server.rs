//! Accepts connections, pairs new devices and runs one session at a time.

use crate::{control::Status, input, log, logbook, service, session};
use deskwire_core::{
    files::Inbox,
    secure::{accept, is_local, new_code, Accepted, Identity, Receiver, Sender},
};
use std::{
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION};

const PAIRING_TIME: Duration = Duration::from_secs(600);
const PAIRING_TRIES: u32 = 5;
/// Connections still proving who they are.
const MAX_WAITING: usize = 8;

struct Pairing {
    code: String,
    until: Instant,
    tries: u32,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    pub addr: SocketAddr,
    /// Local time it connected.
    pub since: String,
}

pub struct Server {
    pub addr: SocketAddr,
    me: Identity,
    fps: u32,
    pairing: Mutex<Option<Pairing>>,
    /// The device that used the latest pairing code.
    paired: Mutex<Option<SocketAddr>>,
    devices: Mutex<Vec<Device>>,
    /// The running session's connection, closed when a new client arrives.
    active: Mutex<Option<TcpStream>>,
    /// Held while a session runs, since only one can capture the screen.
    turn: Mutex<()>,
    waiting: AtomicUsize,
    /// Outlives sessions, so received files can be pasted after a dropout.
    /// The service makes it once someone is signed in.
    inbox: Mutex<Option<Inbox>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The folder with this computer's keys and log.
pub fn home() -> PathBuf {
    if service::active() {
        return service::data();
    }
    match std::env::var_os("DESKWIRE_HOME") {
        Some(d) => d.into(),
        None => PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".deskwire"),
    }
}

impl Server {
    /// Starts listening in the background.
    pub fn start(bind: &str, fps: u32) -> std::io::Result<Arc<Self>> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(std::io::Error::other)? };
        let me = Identity::load(&home())?;
        let listener = TcpListener::bind(bind)?;
        let server = Arc::new(Self {
            addr: listener.local_addr()?,
            me,
            fps,
            pairing: Mutex::default(),
            paired: Mutex::default(),
            devices: Mutex::default(),
            active: Mutex::default(),
            turn: Mutex::default(),
            waiting: AtomicUsize::new(0),
            inbox: Mutex::new((!service::active()).then(|| Inbox::new(home().join("received")))),
        });
        log!("listening on {}", server.addr);
        if input::release_modifiers() {
            log!("released a Ctrl, Shift, Alt or Windows key that was held down");
        }
        let s = server.clone();
        thread::spawn(move || s.listen(listener));
        Ok(server)
    }

    pub fn status(&self) -> Status {
        Status {
            addr: Some(self.addr),
            devices: self.devices(),
            pairing: self.pairing().map(|(code, left)| (left.as_secs(), Some(code))),
            just_paired: self.just_paired(),
            paired: self.me.trusted().len(),
        }
    }

    pub fn has_paired_devices(&self) -> bool {
        !self.me.trusted().is_empty()
    }

    /// Makes a new one-time code, replacing any earlier one.
    pub fn open_pairing(&self) -> String {
        let code = new_code();
        *lock(&self.paired) = None;
        *lock(&self.pairing) = Some(Pairing { code: code.clone(), until: Instant::now() + PAIRING_TIME, tries: PAIRING_TRIES });
        log!("pairing opened for 10 minutes");
        code
    }

    pub fn close_pairing(&self) {
        *lock(&self.pairing) = None;
        log!("pairing closed");
    }

    /// The current code and how long it still works.
    pub fn pairing(&self) -> Option<(String, Duration)> {
        let now = Instant::now();
        lock(&self.pairing).as_ref().filter(|p| now < p.until).map(|p| (p.code.clone(), p.until - now))
    }

    pub fn just_paired(&self) -> Option<SocketAddr> {
        *lock(&self.paired)
    }

    pub fn devices(&self) -> Vec<Device> {
        lock(&self.devices).clone()
    }

    /// Ends the session, giving it a moment to release any held keys.
    pub fn stop(&self) {
        if let Some(s) = lock(&self.active).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        let t = Instant::now();
        while !lock(&self.devices).is_empty() && t.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn listen(self: Arc<Self>, listener: TcpListener) {
        for s in listener.incoming() {
            let Ok(s) = s else { continue };
            let local = s.peer_addr().is_ok_and(|a| is_local(a.ip()));
            if !local || self.waiting.load(SeqCst) >= MAX_WAITING {
                continue;
            }
            self.waiting.fetch_add(1, SeqCst);
            let me = self.clone();
            thread::spawn(move || {
                let r = me.greet(s);
                me.waiting.fetch_sub(1, SeqCst);
                if let Some((addr, tx, rx)) = r {
                    me.serve(addr, tx, rx);
                }
            });
        }
    }

    fn greet(&self, s: TcpStream) -> Option<(SocketAddr, Sender, Receiver)> {
        let from = s.peer_addr().ok()?;
        // Only a connection that asks to pair should use up a try.
        let mut kind = [0];
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let pairing = s.peek(&mut kind).is_ok() && kind[0] == b'P';
        let code = self.pairing().map(|p| p.0);
        match accept(s, &self.me, code.as_deref()) {
            Ok(Accepted::Session(tx, rx)) => return Some((from, tx, rx)),
            Ok(Accepted::Paired) => {
                log!("{from} paired");
                *lock(&self.pairing) = None;
                *lock(&self.paired) = Some(from);
            }
            Err(e) => {
                log!("{from} refused: {e}");
                if pairing && code.is_some() {
                    self.wrong_code();
                }
            }
        }
        None
    }

    fn wrong_code(&self) {
        let mut p = lock(&self.pairing);
        if let Some(q) = p.as_mut() {
            q.tries -= 1;
            if q.tries == 0 {
                *p = None;
                log!("pairing closed after too many wrong codes");
            }
        }
    }

    fn serve(&self, addr: SocketAddr, tx: Sender, rx: Receiver) {
        let Ok(socket) = tx.socket() else { return };
        // The newest client wins, so reconnecting after a dropout is immediate.
        if let Some(old) = lock(&self.active).replace(socket) {
            let _ = old.shutdown(Shutdown::Both);
        }
        let _turn = lock(&self.turn);
        /// Leaves the list even if the session panics.
        struct Listed<'a>(&'a Server, SocketAddr);
        impl Drop for Listed<'_> {
            fn drop(&mut self) {
                lock(&self.0.devices).retain(|d| d.addr != self.1);
                log!("{} disconnected", self.1);
            }
        }
        lock(&self.devices).push(Device { addr, since: logbook::clock() });
        log!("{addr} connected");
        let _listed = Listed(self, addr);
        if let Err(e) = session::run(tx, rx, self.fps, &self.inbox) {
            log!("session: {e}");
        }
    }
}
