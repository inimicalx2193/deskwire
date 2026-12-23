//! One connected client: screen out, input in, clipboard both ways.

use crate::{
    blocked,
    capture::Capture,
    clip::{Clip, Copied},
    desktop,
    input::Input,
    server::home,
    service, user,
    video::Encoder,
};
use deskwire_core::{
    files::{self, size_text, Event, Inbox, Outbox, Sent},
    planner::{pack, Planner},
    secure::{Receiver, Sender},
    segments::hash_frame,
    wire::{clip_messages, ClipJoin, Frame, Msg, Result, NOTICES},
};
use std::{
    collections::VecDeque,
    net::{Shutdown, TcpStream},
    os::windows::io::AsRawSocket,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Networking::WinSock::{WSAIoctl, SIO_TCP_INFO, SOCKET, TCP_INFO_v0},
    System::{
        Com::{CoInitializeEx, COINIT_MULTITHREADED},
        Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED},
    },
};

/// Frames sent but not yet shown. Newer screen content waits here, unsent,
/// so a slow link skips frames instead of falling behind.
const MAX_IN_FLIGHT: usize = 2;
/// Exact pixels may take about this long to send before video takes over.
const FRAME_SEND_TIME: f64 = 0.010;
/// With a frame unconfirmed for this long, small messages follow it. They let
/// the receiver report a lost packet at once. Otherwise Windows waits 300 ms
/// before resending, and doubles that each time the resent packet is lost.
const NUDGE_AFTER: Duration = Duration::from_millis(30);
/// Frames slower than this are reported, with the likely cause.
const SLOW: Duration = Duration::from_millis(400);
/// The client pings every second.
const SILENCE: Duration = Duration::from_secs(5);

struct Flow {
    in_flight: VecDeque<(u32, usize, Instant)>,
    last_ack: Instant,
    /// Estimated bytes per second.
    speed: f64,
    /// Round trip of a small frame, in seconds.
    rtt: f64,
}

impl Flow {
    fn ack(&mut self, id: u32, now: Instant) {
        while let Some(&(front, size, sent)) = self.in_flight.front() {
            if front > id {
                break;
            }
            self.in_flight.pop_front();
            let trip = (now - sent).as_secs_f64();
            if size < 4000 {
                // Falls at once, rises slowly.
                self.rtt = trip.min(self.rtt * 1.02 + 0.0001);
            } else if front == id {
                let busy = if sent > self.last_ack { trip - self.rtt } else { (now - self.last_ack).as_secs_f64() };
                let v = (size as f64 / busy.max(0.0005)).clamp(100e3, 60e6);
                self.speed += (v - self.speed) * 0.2;
            }
        }
        self.last_ack = now;
    }
}

struct Shared {
    flow: Mutex<Flow>,
    acked: Condvar,
    /// (screen and replies, clipboard); the first always goes first.
    out: Mutex<(VecDeque<Vec<u8>>, VecDeque<Vec<u8>>)>,
    queued: Condvar,
    closed: AtomicBool,
    refresh: AtomicBool,
    screen: (AtomicUsize, AtomicUsize),
    clip: Clip,
    files: Outbox,
    /// The client understands `Blocked`.
    notices: AtomicBool,
}

impl Shared {
    fn send(&self, m: &Msg) {
        self.out.lock().unwrap().0.push_back(m.encode());
        self.queued.notify_one();
    }

    fn close(&self) {
        self.closed.store(true, Relaxed);
        // Taking each lock first means no waiter can miss the wake-up.
        drop(self.flow.lock().unwrap());
        self.acked.notify_all();
        drop(self.out.lock().unwrap());
        self.queued.notify_all();
        self.files.close();
        self.clip.close();
    }

    fn open(&self) -> bool {
        !self.closed.load(Relaxed)
    }
}

/// Runs `f` with the signed-in user's rights and their Deskwire folder. The
/// service waits for someone to sign in: with its own rights, copying would
/// reach files that the user may not open.
fn as_user(sh: &Shared, what: &str, f: impl FnOnce(PathBuf)) {
    if !service::active() {
        return f(home());
    }
    let mut told = false;
    while sh.open() {
        match user::become_user() {
            Ok(u) => return f(u.profile.join(".deskwire")),
            Err(e) if !told => {
                told = true;
                crate::log!("{what} waits until someone is signed in ({e})");
            }
            Err(_) => {}
        }
        thread::sleep(Duration::from_millis(300));
    }
}

/// Runs until the client leaves.
pub fn run(tx: Sender, mut rx: Receiver, fps: u32, inbox: &Mutex<Option<Inbox>>) -> Result<()> {
    let socket = tx.socket()?;
    socket.set_read_timeout(Some(SILENCE))?;
    socket.set_write_timeout(Some(SILENCE))?;
    rx.limit = 1 << 20;
    let sh = Shared {
        flow: Mutex::new(Flow { in_flight: VecDeque::new(), last_ack: Instant::now(), speed: 2e6, rtt: 0.02 }),
        acked: Condvar::new(),
        out: Default::default(),
        queued: Condvar::new(),
        closed: AtomicBool::new(false),
        refresh: AtomicBool::new(false),
        screen: (AtomicUsize::new(1), AtomicUsize::new(1)),
        clip: Clip::new(),
        files: Outbox::default(),
        notices: AtomicBool::new(false),
    };
    let part = |name: &'static str, r: Result<()>| {
        if let (Err(e), true) = (&r, sh.open()) {
            crate::log!("{name}: {e}");
        }
        sh.close();
        let _ = socket.shutdown(Shutdown::Both);
    };
    let (sh, part) = (&sh, &part);
    thread::scope(|s| {
        s.spawn(move || part("sending", write_loop(sh, tx)));
        s.spawn(move || part("screen", screen_loop(sh, fps).map_err(std::io::Error::other)));
        s.spawn(move || clip_loop(sh));
        s.spawn(move || blocked_loop(sh));
        s.spawn(move || {
            // Behind the screen in the queue, like copied text.
            let send = |m: Msg| {
                sh.out.lock().unwrap().1.push_back(m.encode());
                sh.queued.notify_one();
            };
            as_user(sh, "copying files from here", |_| sh.files.run(send, |r| match r {
                Sent::Progress { percent: 0, total } => crate::log!("sending copied files ({})", size_text(total)),
                Sent::Progress { .. } => {}
                Sent::Done { items, bytes } => crate::log!("sent {items} copied files and folders ({})", size_text(bytes)),
                Sent::TooBig(n) => crate::log!("copied files not sent: {} is over the 1 GB limit", size_text(n)),
                Sent::Cancelled => crate::log!("stopped sending the copied files"),
                Sent::Failed(e) => crate::log!("copied files not sent: {e}"),
            }));
        });
        let (to_inbox, arrived) = mpsc::channel();
        s.spawn(move || as_user(sh, "copying files to here", |dir| {
            let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
            let inbox = inbox.get_or_insert_with(|| Inbox::new(dir.join("received")));
            inbox.run(arrived, |n| sh.send(&Msg::FileAck(n)), |e| match e {
                Event::Progress { .. } => {}
                Event::Done(paths) => {
                    sh.clip.set(Copied::Files(paths));
                    crate::log!("received copied files, ready to paste");
                }
                Event::TooBig(n) => crate::log!("files copied on the client not received: {} is over the 1 GB limit", size_text(n)),
                Event::Failed(e) => crate::log!("files copied on the client not received: {e}"),
            });
        }));
        let watched = socket.try_clone();
        s.spawn(move || watched.map(|w| watch_loop(sh, &w)));
        part("receiving", read_loop(sh, &mut rx, to_inbox));
    });
    Ok(())
}

fn write_loop(sh: &Shared, mut tx: Sender) -> Result<()> {
    loop {
        let next = {
            let mut q = sh.out.lock().unwrap();
            loop {
                if !sh.open() {
                    return Ok(());
                }
                if let Some(m) = q.0.pop_front().or_else(|| q.1.pop_front()) {
                    break m;
                }
                q = sh.queued.wait(q).unwrap();
            }
        };
        tx.send_encoded(&next)?;
    }
}

fn read_loop(sh: &Shared, rx: &mut Receiver, to_inbox: mpsc::Sender<Msg>) -> Result<()> {
    let mut input = Input::default();
    let mut clip = ClipJoin::default();
    while sh.open() {
        let m = rx.recv()?;
        input.recover();
        match m {
            Msg::Ack(id) => {
                sh.flow.lock().unwrap().ack(id, Instant::now());
                sh.acked.notify_all();
            }
            Msg::Refresh => {
                crate::log!("the client could not show a frame and asked for a complete picture");
                sh.refresh.store(true, Relaxed);
            }
            Msg::Ping(v) => {
                if v == files::HELLO {
                    sh.files.ready();
                    sh.send(&Msg::FilesOk);
                }
                if v == NOTICES {
                    sh.notices.store(true, Relaxed);
                }
                sh.send(&Msg::Pong(v));
            }
            Msg::FileAck(n) => sh.files.confirmed(n),
            m @ (Msg::FilesStart { .. } | Msg::FileEntry { .. } | Msg::FileData(_) | Msg::FilesEnd(_) | Msg::FilesTooBig(_)) => {
                let _ = to_inbox.send(m);
            }
            Msg::Clip { last, bytes } => {
                if let Some(text) = clip.push(last, &bytes)? {
                    sh.clip.set(Copied::Text(text));
                }
            }
            m => input.handle(&m, sh.screen.0.load(Relaxed), sh.screen.1.load(Relaxed)),
        }
    }
    Ok(())
}

fn tcp_info(s: &TcpStream) -> TCP_INFO_v0 {
    let (version, mut info, mut n) = (0u32, TCP_INFO_v0::default(), 0);
    unsafe {
        WSAIoctl(
            SOCKET(s.as_raw_socket() as usize),
            SIO_TCP_INFO,
            Some(&version as *const u32 as *const _),
            4,
            Some(&mut info as *mut TCP_INFO_v0 as *mut _),
            std::mem::size_of::<TCP_INFO_v0>() as u32,
            &mut n,
            None,
            None,
        );
    }
    info
}

/// Speeds up recovery from lost packets, and reports slow frames.
fn watch_loop(sh: &Shared, socket: &TcpStream) {
    let start = Instant::now();
    let mut before = tcp_info(socket);
    // The oldest unconfirmed frame, and the bytes undelivered once it was slow.
    let mut slow: Option<(u32, usize, Instant, u32)> = None;
    while sh.open() {
        thread::sleep(Duration::from_millis(15));
        let front = sh.flow.lock().unwrap().in_flight.front().copied();
        if let Some((id, size, sent, waiting)) = slow {
            if front.map(|f| f.0) != Some(id) {
                let now = tcp_info(socket);
                crate::log!(
                    "slow at {:.1} s: a {} KB frame took {} ms; {} KB sent again, {} timeouts; {}",
                    start.elapsed().as_secs_f64(),
                    size / 1024,
                    sent.elapsed().as_millis(),
                    now.BytesRetrans.wrapping_sub(before.BytesRetrans) / 1024,
                    now.TimeoutEpisodes.wrapping_sub(before.TimeoutEpisodes),
                    if waiting > 0 { "the network was slow" } else { "it had arrived, so the client was slow" },
                );
                slow = None;
            }
        }
        let Some((id, size, sent)) = front else {
            before = tcp_info(socket);
            continue;
        };
        if sent.elapsed() > NUDGE_AFTER && sh.out.lock().unwrap().0.is_empty() {
            sh.send(&Msg::Pong(0));
        }
        if slow.is_none() && sent.elapsed() > SLOW {
            // Nudges are tiny, so anything larger is part of the frame.
            let waiting = tcp_info(socket).BytesInFlight;
            slow = Some((id, size, sent, if waiting > 1000 { waiting } else { 0 }));
        }
    }
}

/// Tells the client when Windows starts or stops ignoring its input.
fn blocked_loop(sh: &Shared) {
    let (mut before, mut logged, mut told) = (blocked::NO, blocked::NO, blocked::NO);
    while sh.open() {
        thread::sleep(Duration::from_millis(200));
        let now = blocked::now();
        // Two equal answers in a row, to skip windows that only flash by.
        if std::mem::replace(&mut before, now) != now {
            continue;
        }
        if logged != now {
            logged = now;
            crate::log!("{}", match now {
                blocked::NO => "the client can control this computer again",
                blocked::ADMIN_WINDOW => "an administrator window is in front, so Windows ignores the client's input",
                _ => "an admin prompt or the lock screen is showing, so Windows ignores the client's input",
            });
        }
        if told != now && sh.notices.load(Relaxed) {
            told = now;
            sh.send(&Msg::Blocked(now));
        }
    }
}

/// Sends text and files copied on this computer while the client is connected.
fn clip_loop(sh: &Shared) {
    sh.clip.watch(|| sh.open(), |c| match c {
        // Whatever it is, it replaces files copied before.
        Copied::Changed => sh.files.cancel(),
        Copied::Files(paths) => sh.files.offer(paths),
        Copied::Text(text) => {
            let mut q = sh.out.lock().unwrap();
            q.1.extend(clip_messages(&text).iter().map(Msg::encode));
            drop(q);
            sh.queued.notify_one();
        }
        Copied::Failed(e) => crate::log!("clipboard: {e}"),
    });
}
fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64
}

fn screen_loop(sh: &Shared, fps: u32) -> windows::core::Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        // Keeps the laptop awake for as long as this thread lives.
        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
    }
    let mut id = 0;
    let mut told = false;
    while sh.open() {
        // Capture stops at the lock screen, admin prompts and mode changes.
        let e = match desktop::follow().and_then(|_| Capture::new()) {
            Ok(cap) => {
                told = false;
                match stream(sh, cap, fps, &mut id) {
                    Ok(()) => return Ok(()),
                    Err(e) => e,
                }
            }
            Err(e) => e,
        };
        if !told {
            crate::log!("screen capture paused: {e}");
            told = true;
        }
        // The service can carry on at once on the new desktop.
        thread::sleep(Duration::from_millis(if service::active() { 30 } else { 200 }));
    }
    Ok(())
}

/// Streams until the client leaves, or fails if capture must restart.
fn stream(sh: &Shared, cap: Capture, fps: u32, id: &mut u32) -> windows::core::Result<()> {
    let (w, h) = (cap.w, cap.h);
    sh.screen.0.store(w, Relaxed);
    sh.screen.1.store(h, Relaxed);
    sh.send(&Msg::Screen { w: w as u16, h: h as u16 });

    let start = Instant::now();
    let gap = Duration::from_secs(1) / fps;
    let mut px = vec![0u8; w * h * 4];
    let mut cur = None;
    let mut planner = Planner::new(w, h);
    let mut encoder: Option<Encoder> = None;
    let mut video_from = start;
    let mut visible = None;
    let mut unsent = false;
    let mut last_send = start - gap;

    loop {
        // Wait for room, so the frame we grab next is the newest one.
        let (speed, rtt) = {
            let mut f = sh.flow.lock().unwrap();
            while sh.open() && f.in_flight.len() >= MAX_IN_FLIGHT {
                f = sh.acked.wait(f).unwrap();
            }
            (f.speed, f.rtt)
        };
        if !sh.open() {
            return Ok(());
        }
        if let Some(d) = (last_send + gap).checked_duration_since(Instant::now()) {
            thread::sleep(d);
        }

        let wait = if unsent { 0 } else if planner.has_soft() { 8 } else { 100 };
        let up = cap.next(wait, cur.is_none(), &mut px)?;
        let time_us = now_us();
        for m in &up.pointer {
            if let Msg::PointerVisible(v) = m {
                if visible.replace(*v) == Some(*v) {
                    continue;
                }
            }
            sh.send(m);
        }
        if up.image {
            cur = Some(hash_frame(&px, w, h));
        }
        // Sharpening waits until nothing else is on its way.
        let busy = !sh.flow.lock().unwrap().in_flight.is_empty();
        let refresh = sh.refresh.swap(false, Relaxed);
        if refresh {
            planner.reset();
            encoder = None;
        }
        let Some(cur) = &cur else { continue };
        if !up.image && !refresh && !unsent && (busy || !planner.has_soft()) {
            continue;
        }

        let budget = ((speed * FRAME_SEND_TIME) as usize).clamp(12 * 1024, 128 * 1024);
        let plan = planner.plan(&px, cur, budget, start.elapsed().as_millis() as u64, up.image, Instant::now() >= video_from);
        unsent = plan.more;
        if plan.is_empty() {
            continue;
        }

        let (mut packets, mut video_sent) = (Vec::new(), false);
        if !plan.video.is_empty() {
            let bits = (speed * 8.0 * 0.7).clamp(3e6, 50e6) as u32;
            let r = match &mut encoder {
                Some(e) => {
                    e.set_bitrate(bits);
                    e.encode()
                }
                None => Encoder::new(&cap, bits).and_then(|e| encoder.insert(e).encode()),
            };
            match r {
                Ok((p, current)) => (packets, video_sent) = (p, current),
                Err(e) => {
                    crate::log!("video encoding failed, trying again in a second: {e}");
                    video_from = Instant::now() + Duration::from_secs(1);
                    encoder = None;
                }
            }
            unsent |= !video_sent;
        }

        let digest = planner.commit(&plan, cur, video_sent);
        *id += 1;
        let body = Msg::Frame(Frame {
            id: *id,
            time_us,
            digest,
            dy: plan.dy,
            data: pack(&px, w, &plan.pixels),
            moves: plan.moves,
            video: if video_sent { plan.video } else { Vec::new() },
            pixels: plan.pixels,
            packets,
        })
        .encode();
        last_send = Instant::now();
        sh.flow.lock().unwrap().in_flight.push_back((*id, body.len(), last_send));
        sh.out.lock().unwrap().0.push_back(body);
        sh.queued.notify_one();
        if std::env::var_os("DESKWIRE_TRACE").is_some() {
            println!("frame {id} budget {budget} speed {:.1} Mbit/s rtt {:.1} ms", speed * 8e-6, rtt * 1e3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_estimate_follows_the_link() {
        let mut now = Instant::now();
        let mut f = Flow { in_flight: VecDeque::new(), last_ack: now, speed: 2e6, rtt: 0.02 };
        for (rate, id0) in [(10e6, 0u32), (1e6, 1000)] {
            for i in 0..100 {
                let (id, size) = (id0 + i, if i % 3 == 0 { 500 } else { 40_000 });
                now += Duration::from_millis(5);
                f.in_flight.push_back((id, size, now));
                now += Duration::from_secs_f64(0.004 + size as f64 / rate);
                f.ack(id, now);
            }
            assert!((f.speed / rate - 1.0).abs() < 0.25, "{} for {rate}", f.speed);
            assert!(f.in_flight.is_empty());
        }
    }
}
