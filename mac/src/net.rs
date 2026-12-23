//! The connection to the host. Runs off the main thread and reconnects.

use crate::{app, video::Decoder};
use deskwire_core::{
    canvas::Canvas,
    files::{size_text, Event, Inbox, Outbox, Sent, HELLO},
    secure::{connect, Identity, Key, Receiver, Sender},
    wire::{bad, ClipJoin, Msg, Result, NOTICES},
};
use objc2::{rc::Retained, runtime::AnyObject, AnyThread};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use objc2_io_surface::{
    IOSurface, IOSurfaceLockOptions, IOSurfacePropertyKeyBytesPerElement, IOSurfacePropertyKeyHeight,
    IOSurfacePropertyKeyPixelFormat, IOSurfacePropertyKeyWidth,
};
use std::{
    io::ErrorKind,
    net::{Shutdown, TcpStream, ToSocketAddrs},
    path::PathBuf,
    ptr::null_mut,
    sync::{mpsc, Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Asks for a new pairing after this many refusals in a row. One alone can
/// also mean that the host was just closing.
const REFUSALS: u32 = 3;

static OUT: Mutex<Option<mpsc::Sender<Msg>>> = Mutex::new(None);

/// Sends files copied on this Mac, while connected.
static FILES: Mutex<Option<Arc<Outbox>>> = Mutex::new(None);

/// Sends these files, or stops sending with None. Returns false when there is
/// no connection.
pub fn offer_files(paths: Option<Vec<PathBuf>>) -> bool {
    let files = FILES.lock().unwrap();
    let Some(f) = files.as_ref() else { return false };
    match paths {
        Some(p) => f.offer(p),
        None => f.cancel(),
    }
    true
}

fn too_big(bytes: u64) -> String {
    format!("They are {} in total. One copy can hold up to 1 GB.", size_text(bytes))
}

/// False while the window is closed.
static WANTED: Mutex<bool> = Mutex::new(true);
static WAKE: Condvar = Condvar::new();
/// The open connection, so the main thread can end it.
static SOCKET: Mutex<Option<TcpStream>> = Mutex::new(None);

/// Connects, or disconnects and stays that way.
pub fn set_wanted(wanted: bool) {
    *WANTED.lock().unwrap() = wanted;
    WAKE.notify_all();
    if !wanted {
        if let Some(s) = SOCKET.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

fn wanted() -> bool {
    *WANTED.lock().unwrap()
}

/// Queues a message. Returns false when there is no connection.
pub fn send(m: Msg) -> bool {
    OUT.lock().unwrap().as_ref().is_some_and(|o| o.send(m).is_ok())
}

pub fn dial(addr: &str) -> Result<TcpStream> {
    let a = addr.to_socket_addrs()?.next().ok_or_else(|| bad("that address was not found"))?;
    TcpStream::connect_timeout(&a, Duration::from_secs(3))
}

pub fn run(me: Identity, mut addr: String, mut host: Key, received: PathBuf) {
    // Outlives connections, so received files can be pasted after a dropout.
    let inbox = Arc::new(Mutex::new(Inbox::new(received)));
    let mut refusals = 0;
    loop {
        if !wanted() {
            app::set_status(false, "Not connected".into());
            let mut w = WANTED.lock().unwrap();
            while !*w {
                w = WAKE.wait(w).unwrap();
            }
            drop(w);
            app::set_status(false, format!("Connecting to {addr}"));
        }
        let link = dial(&addr).and_then(|s| {
            let r = connect(s, &me, &host);
            let refused = r.as_ref().is_err_and(|e| e.kind() == ErrorKind::PermissionDenied);
            refusals = if refused { refusals + 1 } else { 0 };
            r
        });
        let r = link.and_then(|(tx, rx)| session(tx, rx, &addr, &inbox));
        *OUT.lock().unwrap() = None;
        *SOCKET.lock().unwrap() = None;
        if let Some(f) = FILES.lock().unwrap().take() {
            f.close();
        }
        app::copy_disconnected();
        app::set_blocked(0);
        if wanted() && refusals >= REFUSALS {
            refusals = 0;
            app::set_status(false, "This Mac needs to be paired again".into());
            // On Cancel, this stays disconnected until the window is opened.
            if let Some(new) = app::pair_again(me.clone(), addr.clone()) {
                (addr, host) = new;
                app::set_status(false, format!("Connecting to {addr}"));
            }
        } else if wanted() {
            let why = r.err().map_or(String::new(), |e| format!(" ({e})"));
            app::set_status(false, format!("Reconnecting to {addr}{why}"));
            thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Sends queued messages in order, and a ping every second.
fn write_loop(mut tx: Sender, rx: mpsc::Receiver<Msg>) -> Result<()> {
    let every = Duration::from_secs(1);
    let mut next = Instant::now();
    loop {
        if Instant::now() >= next {
            tx.send(&Msg::Ping(0))?;
            next = Instant::now() + every;
        }
        match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(m) => tx.send(&m)?,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

fn session(tx: Sender, mut rx: Receiver, addr: &str, inbox: &Arc<Mutex<Inbox>>) -> Result<()> {
    let socket = tx.socket()?;
    *SOCKET.lock().unwrap() = Some(tx.socket()?);
    // The window may have closed while this was connecting.
    if !wanted() {
        return Ok(());
    }
    let (out, queue) = mpsc::channel();
    *OUT.lock().unwrap() = Some(out.clone());
    let closer = tx.socket()?;
    thread::spawn(move || {
        let _ = write_loop(tx, queue);
        let _ = closer.shutdown(Shutdown::Both);
    });
    app::set_status(true, format!("Connected to {addr}"));

    let files = Arc::new(Outbox::default());
    *FILES.lock().unwrap() = Some(files.clone());
    let _ = out.send(Msg::Ping(HELLO));
    let _ = out.send(Msg::Ping(NOTICES));
    let (f, o) = (files.clone(), out.clone());
    thread::spawn(move || {
        f.run(|m| drop(o.send(m)), |r| match r {
            Sent::Progress { percent, total } => app::copying("Copying files to Windows", percent, total),
            Sent::Done { .. } => app::copied("Files ready to paste on Windows", "Click where you want them in Deskwire, then press Cmd+V.".into()),
            Sent::TooBig(n) => app::copied("Files not copied", too_big(n)),
            Sent::Cancelled => app::hide_copy(),
            Sent::Failed(e) => app::copied("Files not copied", e.to_string()),
        })
    });
    let (to_inbox, arrived) = mpsc::channel();
    let (inbox, o) = (inbox.clone(), out.clone());
    thread::spawn(move || {
        let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
        inbox.run(arrived, |n| drop(o.send(Msg::FileAck(n))), |e| match e {
            Event::Progress { percent, total } => app::copying("Copying files to this Mac", percent, total),
            Event::Done(paths) => {
                app::set_copied_files(paths);
                app::copied("Files ready to paste on this Mac", "Open a folder in Finder, then press Cmd+V.".into());
            }
            Event::TooBig(n) => app::copied("Files not copied", too_big(n)),
            Event::Failed(e) => app::copied("Files not copied", e),
        });
    });
    let r = read_loop(&mut rx, &out, &files, to_inbox);
    let _ = socket.shutdown(Shutdown::Both);
    r
}

struct Screen {
    canvas: Canvas,
    decoder: Decoder,
    pool: Vec<Retained<IOSurface>>,
    next: usize,
    checked: Instant,
}

fn read_loop(rx: &mut Receiver, out: &mpsc::Sender<Msg>, files: &Outbox, to_inbox: mpsc::Sender<Msg>) -> Result<()> {
    let mut screen: Option<Screen> = None;
    let mut clip = ClipJoin::default();
    loop {
        match rx.recv()? {
            Msg::Screen { w, h } => {
                screen = Some(Screen::new(w as usize, h as usize)?);
                app::set_host_size(w, h);
            }
            Msg::Frame(f) => {
                let s = screen.as_mut().ok_or_else(|| bad("a frame came before the screen size"))?;
                let ok = s.decoder.decode(&f.packets).and_then(|v| s.canvas.apply(&f, v.as_deref())).and_then(|_| s.verify(f.digest));
                match ok {
                    Ok(()) => app::show(Surface(s.surface()?)),
                    Err(e) => {
                        // Start again from a complete picture.
                        eprintln!("frame {}: {e}", f.id);
                        s.decoder = Decoder::new(s.canvas.w, s.canvas.h);
                        let _ = out.send(Msg::Refresh);
                    }
                }
                let _ = out.send(Msg::Ack(f.id));
            }
            Msg::Pointer { w, h, hot_x, hot_y, rgba } => app::set_pointer(app::Pointer { w, h, hot_x, hot_y, rgba }),
            Msg::PointerVisible(v) => app::set_pointer_visible(v),
            Msg::Clip { last, bytes } => {
                if let Some(text) = clip.push(last, &bytes)? {
                    app::set_clipboard(text);
                }
            }
            Msg::Blocked(why) => app::set_blocked(why),
            Msg::FilesOk => files.ready(),
            Msg::FileAck(n) => files.confirmed(n),
            m @ (Msg::FilesStart { .. } | Msg::FileEntry { .. } | Msg::FileData(_) | Msg::FilesEnd(_) | Msg::FilesTooBig(_)) => {
                let _ = to_inbox.send(m);
            }
            _ => {}
        }
    }
}

/// A finished picture on its way to the main thread.
pub struct Surface(pub Retained<IOSurface>);
// SAFETY: IOSurface may be used from any thread, and the network thread does
// not write to it again while the window server is using it.
unsafe impl Send for Surface {}

impl Screen {
    fn new(w: usize, h: usize) -> Result<Self> {
        let pool = (0..4).map(|_| new_surface(w, h)).collect::<Option<Vec<_>>>();
        Ok(Self {
            canvas: Canvas::new(w, h),
            decoder: Decoder::new(w, h),
            pool: pool.ok_or_else(|| bad("could not make a picture buffer"))?,
            next: 0,
            checked: Instant::now(),
        })
    }

    /// Now and then, checks that the picture matches the host's exactly.
    fn verify(&mut self, digest: u64) -> Result<()> {
        if digest == 0 || self.checked.elapsed() < Duration::from_secs(2) {
            return Ok(());
        }
        self.checked = Instant::now();
        if self.canvas.digest() == digest { Ok(()) } else { Err(bad("the picture differs from the host's")) }
    }

    /// Copies the canvas into a buffer that is not on screen.
    fn surface(&mut self) -> Result<Retained<IOSurface>> {
        let n = self.pool.len();
        let free = (1..=n).map(|i| (self.next + i) % n).find(|&i| !self.pool[i].isInUse());
        self.next = free.unwrap_or((self.next + 1) % n);
        let s = &self.pool[self.next];
        let row = self.canvas.w * 4;
        unsafe {
            if s.lockWithOptions_seed(IOSurfaceLockOptions(0), null_mut()) != 0 {
                return Err(bad("could not use a picture buffer"));
            }
            let (base, stride) = (s.baseAddress().as_ptr() as *mut u8, s.bytesPerRow() as usize);
            for (y, src) in self.canvas.px.chunks_exact(row).enumerate() {
                std::ptr::copy_nonoverlapping(src.as_ptr(), base.add(y * stride), row);
            }
            s.unlockWithOptions_seed(IOSurfaceLockOptions(0), null_mut());
        }
        Ok(s.clone())
    }
}

fn new_surface(w: usize, h: usize) -> Option<Retained<IOSurface>> {
    let number = |v: usize| NSNumber::new_usize(v);
    let (w, h, four, bgra) = (number(w), number(h), number(4), number(0x4247_5241));
    unsafe {
        let keys: [&NSString; 4] =
            [IOSurfacePropertyKeyWidth, IOSurfacePropertyKeyHeight, IOSurfacePropertyKeyBytesPerElement, IOSurfacePropertyKeyPixelFormat];
        let values: [&AnyObject; 4] = [&w, &h, &four, &bgra];
        let d = NSDictionary::from_slices(&keys, &values);
        IOSurface::initWithProperties(IOSurface::alloc(), &d)
    }
}
