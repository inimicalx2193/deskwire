//! Headless client that measures the host and checks its output.
//!
//! deskwire-test pair ADDR CODE
//! deskwire-test run ADDR LABEL SECONDS [Mbit/s limit]
//! deskwire-test get ADDR FOLDER [Mbit/s limit]   (waits for files copied on the host)
//! deskwire-test put ADDR PATH   (copies files to the host)
//! deskwire-test watch ADDR SECONDS   (prints when Windows ignores input, and pointer changes)
//! deskwire-test act ADDR FOLDER SECONDS SCANCODE   (presses a key half-way; saves pictures from before it and at the end)
//! deskwire-test hold ADDR      (holds F24 down until disconnected)
//! deskwire-test input ADDR     (moves the pointer, presses F24, copies text)

#[path = "../../host/src/clipboard.rs"]
mod clipboard;
mod decode;

use decode::Decoder;
use deskwire_core::{
    canvas::Canvas,
    files::{Event, Inbox, Outbox, Sent, HELLO},
    secure::{connect, pair, Identity, Receiver, Sender},
    segments::seg_bytes,
    wire::{bad, clip_messages, ClipJoin, Frame, Msg, Result, NOTICES},
};
use std::{
    net::{Shutdown, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::Win32::{
    Foundation::POINT,
    Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION},
    System::{
        Com::{CoInitializeEx, COINIT_MULTITHREADED},
        DataExchange::CountClipboardFormats,
    },
    UI::{HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2}, Input::KeyboardAndMouse::GetAsyncKeyState, WindowsAndMessaging::GetCursorPos},
};

fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64
}

fn open(me: &Identity, addr: &str) -> Result<(Arc<Mutex<Sender>>, Receiver, TcpStream)> {
    let host = *me.trusted().first().ok_or_else(|| bad("not paired with any host"))?;
    let (tx, rx) = connect(TcpStream::connect(addr)?, me, &host)?;
    let socket = tx.socket()?;
    let tx = Arc::new(Mutex::new(tx));
    let ping = tx.clone();
    thread::spawn(move || {
        for i in 0.. {
            if ping.lock().unwrap().send(&Msg::Ping(i)).is_err() {
                break;
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
    Ok((tx, rx, socket))
}

fn quantile(v: &[f64], q: f64) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    if v.is_empty() { f64::NAN } else { v[((v.len() - 1) as f64 * q) as usize] }
}

fn line(name: &str, v: &[f64]) {
    println!("{name:<18} p50 {:8.2}  p95 {:8.2}  max {:8.2}", quantile(v, 0.5), quantile(v, 0.95), quantile(v, 1.0));
}

#[derive(Default)]
struct Stats {
    delay: Vec<f64>,
    kb: Vec<f64>,
    video_kb: f64,
    video_frames: usize,
    decode_ms: Vec<f64>,
    exact: usize,
    wrong: usize,
    /// How long the picture stayed partly soft, per episode.
    soft_ms: Vec<f64>,
    /// Average colour error of video when exact pixels replace it.
    soft_error: Vec<f64>,
}

struct Screen {
    canvas: Canvas,
    decoder: Decoder,
    /// Rows last drawn from video, indexed as col * h + row.
    soft: Vec<bool>,
    soft_since: Option<Instant>,
}

impl Screen {
    fn new(w: usize, h: usize) -> Result<Self> {
        Ok(Self {
            canvas: Canvas::new(w, h),
            decoder: Decoder::new(w, h).map_err(std::io::Error::other)?,
            soft: vec![false; 256 * h],
            soft_since: None,
        })
    }

    fn show(&mut self, f: &Frame, st: &mut Stats) -> Result<()> {
        let t = Instant::now();
        let video = self.decoder.decode(&f.packets)?;
        if !f.packets.is_empty() {
            st.decode_ms.push(t.elapsed().as_secs_f64() * 1e3);
            st.video_kb += f.packets.iter().map(Vec::len).sum::<usize>() as f64 / 1024.0;
            st.video_frames += 1;
        }
        self.canvas.apply(f, video.as_deref())
    }

    /// Slow checks, done after the frame has been timed and acknowledged.
    fn check(&mut self, f: &Frame, before: Option<Vec<u8>>, st: &mut Stats) {
        let (w, h) = (self.canvas.w, self.canvas.h);
        if let Some(old) = before {
            let (mut sum, mut n) = (0u64, 0u64);
            for r in &f.pixels {
                for y in r.rows().filter(|y| self.soft[r.col as usize * h + y]) {
                    let b = seg_bytes(w, r.col as usize, y);
                    sum += old[b.clone()].iter().zip(&self.canvas.px[b.clone()]).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>();
                    n += b.len() as u64 / 4 * 3;
                }
            }
            if n > 0 {
                st.soft_error.push(sum as f64 / n as f64);
            }
        }
        for (runs, soft) in [(&f.video, true), (&f.pixels, false)] {
            for r in runs {
                r.rows().for_each(|y| self.soft[r.col as usize * h + y] = soft);
            }
        }
        if f.digest == 0 {
            self.soft_since.get_or_insert_with(Instant::now);
        } else {
            if let Some(t) = self.soft_since.take() {
                st.soft_ms.push(t.elapsed().as_secs_f64() * 1e3);
            }
            if self.canvas.digest() == f.digest { st.exact += 1 } else { st.wrong += 1 }
        }
    }
}

fn run(me: &Identity, addr: &str, label: &str, secs: f64, mbps: Option<f64>) -> Result<()> {
    let (tx, mut rx, socket) = open(me, addr)?;
    let mut screen: Option<Screen> = None;
    let mut st = Stats::default();
    let start = Instant::now();
    let mut link_free = start;
    while start.elapsed().as_secs_f64() < secs {
        let (m, size) = rx.recv_sized()?;
        if let Some(limit) = mbps {
            // Pretend the message took this long to cross a slow link.
            link_free = link_free.max(Instant::now()) + Duration::from_secs_f64(size as f64 * 8.0 / (limit * 1e6));
            thread::sleep(link_free.saturating_duration_since(Instant::now()));
        }
        match m {
            Msg::Screen { w, h } => screen = Some(Screen::new(w as usize, h as usize)?),
            Msg::Frame(f) => {
                let s = screen.as_mut().ok_or_else(|| bad("frame before screen size"))?;
                let sharpening = f.moves.is_empty() && f.video.is_empty() && s.soft_since.is_some();
                let before = sharpening.then(|| s.canvas.px.clone());
                s.show(&f, &mut st)?;
                let shown = now_us();
                if std::env::var_os("DESKWIRE_FRAMES").is_some() {
                    // Times are within the 1.5 s cycle of bench/tabs.html.
                    let rows = |v: &[deskwire_core::segments::Run]| v.iter().map(|r| r.rows().len()).sum::<usize>();
                    println!("page {} captured {:4} shown {:4} | {:4} KB, rows: video {} exact {}, {}", shown / 1_500_000 % 3,
                        f.time_us / 1000 % 1500, shown / 1000 % 1500, size / 1024, rows(&f.video), rows(&f.pixels), if f.digest == 0 { "soft" } else { "EXACT" });
                }
                tx.lock().unwrap().send(&Msg::Ack(f.id))?;
                st.delay.push(shown.saturating_sub(f.time_us) as f64 / 1e3);
                st.kb.push(size as f64 / 1024.0);
                s.check(&f, before, &mut st);
            }
            _ => {}
        }
    }
    let secs = start.elapsed().as_secs_f64();
    let _ = socket.shutdown(Shutdown::Both);
    let limit = mbps.map_or("no limit".into(), |v| format!("{v} Mbit/s link"));
    println!("== {label} ({limit}): {} frames, {:.1}/s, {:.2} Mbit/s", st.kb.len(), st.kb.len() as f64 / secs, st.kb.iter().sum::<f64>() * 8.0 / 1024.0 / secs);
    line("capture to shown ms", &st.delay);
    line("frame KB", &st.kb);
    if st.video_frames > 0 {
        println!("video in {} frames, {:.0} KB of {:.0} KB", st.video_frames, st.video_kb, st.kb.iter().sum::<f64>());
        line("decode ms", &st.decode_ms);
        line("soft for ms", &st.soft_ms);
        line("soft colour error", &st.soft_error);
    }
    println!("exact-picture checks: {} right, {} WRONG; ended {}", st.exact, st.wrong,
        if screen.is_some_and(|s| s.soft_since.is_none()) { "exact" } else { "partly soft" });
    Ok(())
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        if ok() {
            println!("ok    {what} ({} ms)", t.elapsed().as_millis());
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    println!("FAIL  {what}");
    false
}

fn input(me: &Identity, addr: &str) -> Result<()> {
    let (tx, mut rx, socket) = open(me, addr)?;
    let clip = Arc::new(Mutex::new(None));
    let (got, acks) = (clip.clone(), tx.clone());
    thread::spawn(move || {
        let mut join = ClipJoin::default();
        while let Ok(m) = rx.recv() {
            match m {
                Msg::Frame(f) => {
                    let _ = acks.lock().unwrap().send(&Msg::Ack(f.id));
                }
                Msg::Clip { last, bytes } => {
                    if let Ok(Some(s)) = join.push(last, &bytes) {
                        *got.lock().unwrap() = Some(s);
                    }
                }
                _ => {}
            }
        }
    });
    let send = |m: Msg| tx.lock().unwrap().send(&m);
    thread::sleep(Duration::from_millis(700));

    let cursor = || unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        (p.x, p.y)
    };
    let home = cursor();
    for target in [(301, 203), (0, 0), (1500, 777), home] {
        send(Msg::MouseMove { x: target.0 as u16, y: target.1 as u16 })?;
        wait_for(&format!("pointer moves to {target:?}"), || cursor() == target);
    }

    // F24 exists on no normal keyboard, so nothing reacts to it.
    let held = || unsafe { GetAsyncKeyState(0x87) as u16 & 0x8000 != 0 };
    let f24 = |down| Msg::Key { scan: 0x76, extended: false, down };
    send(f24(true))?;
    wait_for("key goes down", held);
    send(f24(false))?;
    wait_for("key comes up", || !held());

    let saved = clipboard::read();
    if saved.is_none() && unsafe { CountClipboardFormats() } > 0 {
        println!("skip  clipboard: it holds something other than plain text");
    } else {
        let text = format!("deskwire test ✓\nsecond line\n{}", "x".repeat(50_000));
        for m in clip_messages(&text) {
            send(m)?;
        }
        wait_for("copied text reaches this computer", || clipboard::read().as_ref() == Some(&text));
        thread::sleep(Duration::from_millis(300));
        println!("{}  copied text is not echoed back", if clip.lock().unwrap().is_none() { "ok  " } else { "FAIL" });
        let back = "deskwire reply\nsecond line";
        clipboard::write(back).map_err(std::io::Error::other)?;
        wait_for("text copied here reaches the client", || clip.lock().unwrap().as_deref() == Some(back));
        let _ = clipboard::write(saved.as_deref().unwrap_or(""));
    }

    send(f24(true))?;
    wait_for("key goes down again", held);
    let _ = socket.shutdown(Shutdown::Both);
    wait_for("held key is released after a dropout", || !held());
    Ok(())
}

fn get(me: &Identity, addr: &str, dir: &str, mbps: Option<f64>) -> Result<()> {
    let (tx, mut rx, _) = open(me, addr)?;
    let send = |m: Msg| tx.lock().unwrap().send(&m);
    send(Msg::Ping(HELLO))?;
    let (to_inbox, arrived) = std::sync::mpsc::channel();
    let acks = tx.clone();
    let dir = PathBuf::from(dir);
    let done = Arc::new(Mutex::new(false));
    let finished = done.clone();
    thread::spawn(move || {
        Inbox::new(dir).run(arrived, |n| drop(acks.lock().unwrap().send(&Msg::FileAck(n))), |e| match e {
            Event::Progress { percent, .. } => println!("progress {percent}"),
            Event::Done(top) => {
                top.iter().for_each(|p| println!("got {}", p.display()));
                *finished.lock().unwrap() = true;
            }
            e => {
                println!("{e:?}");
                *finished.lock().unwrap() = true;
            }
        });
    });
    // Pings show how long input and screen updates would wait.
    let pings = tx.clone();
    let start = Instant::now();
    thread::spawn(move || {
        while pings.lock().unwrap().send(&Msg::Ping(start.elapsed().as_micros() as u32 | 1 << 31)).is_ok() {
            thread::sleep(Duration::from_millis(25));
        }
    });
    let (mut idle, mut busy, mut bytes, mut began) = (Vec::new(), Vec::new(), 0, None);
    let mut link_free = start;
    while !*done.lock().unwrap() {
        let (m, size) = rx.recv_sized()?;
        if let Some(limit) = mbps {
            link_free = link_free.max(Instant::now()) + Duration::from_secs_f64(size as f64 * 8.0 / (limit * 1e6));
            thread::sleep(link_free.saturating_duration_since(Instant::now()));
        }
        match m {
            Msg::Frame(f) => send(Msg::Ack(f.id))?,
            Msg::FilesOk => println!("the host can share files"),
            Msg::Pong(t) if t >> 31 == 1 => {
                let ms = (start.elapsed().as_micros() as u32 - (t & !(1 << 31))) as f64 / 1e3;
                if began.is_some() { busy.push(ms) } else { idle.push(ms) }
            }
            Msg::FilesStart { .. } | Msg::FileEntry { .. } | Msg::FileData(_) | Msg::FilesEnd(_) | Msg::FilesTooBig(_) => {
                began.get_or_insert_with(Instant::now);
                bytes += size;
                let _ = to_inbox.send(m);
            }
            _ => {}
        }
    }
    let secs = began.map_or(0.0, |b| b.elapsed().as_secs_f64());
    println!("{:.1} MB in {secs:.2} s", bytes as f64 / 1e6);
    line("ping before, ms", &idle);
    line("ping during, ms", &busy);
    Ok(())
}

fn put(me: &Identity, addr: &str, path: &str) -> Result<()> {
    let (tx, mut rx, socket) = open(me, addr)?;
    let outbox = Arc::new(Outbox::default());
    outbox.offer(vec![path.into()]);
    let (o, t) = (outbox.clone(), tx.clone());
    thread::spawn(move || {
        while let Ok(m) = rx.recv() {
            match m {
                Msg::Frame(f) => drop(t.lock().unwrap().send(&Msg::Ack(f.id))),
                Msg::FilesOk => o.ready(),
                Msg::FileAck(n) => o.confirmed(n),
                _ => {}
            }
        }
        o.close();
    });
    tx.lock().unwrap().send(&Msg::Ping(HELLO))?;
    let o = outbox.clone();
    outbox.run(|m| drop(tx.lock().unwrap().send(&m)), |r| {
        match r {
            Sent::Progress { percent, .. } => {
                println!("progress {percent}");
                return;
            }
            Sent::Done { items, bytes } => println!("sent {items} items, {bytes} bytes"),
            Sent::TooBig(n) => println!("too big: {n}"),
            Sent::Cancelled => println!("cancelled"),
            Sent::Failed(e) => println!("failed: {e}"),
        }
        // Lets the host put it on the clipboard.
        thread::sleep(Duration::from_millis(800));
        o.close();
    });
    let _ = socket.shutdown(Shutdown::Both);
    Ok(())
}

fn watch(me: &Identity, addr: &str, seconds: u64) -> Result<()> {
    let (tx, mut rx, _) = open(me, addr)?;
    let send = |m: Msg| tx.lock().unwrap().send(&m);
    let (start, mut pinged) = (Instant::now(), None::<Instant>);
    send(Msg::Ping(NOTICES))?;
    while start.elapsed().as_secs() < seconds {
        match rx.recv()? {
            Msg::Frame(f) => send(Msg::Ack(f.id))?,
            Msg::Blocked(v) => println!("blocked {v} after {:.1} s", start.elapsed().as_secs_f64()),
            Msg::Pointer { w, h, rgba, .. } => {
                let count = |c: [u8; 4]| rgba.chunks_exact(4).filter(|p| *p == c).count();
                println!("pointer {w}x{h}: {} white, {} black after {:.1} s", count([255; 4]), count([0, 0, 0, 255]), start.elapsed().as_secs_f64());
            }
            _ => {}
        }
        if pinged.is_none_or(|t| t.elapsed() > Duration::from_millis(500)) {
            send(Msg::Ping(0))?;
            pinged = Some(Instant::now());
        }
    }
    Ok(())
}

/// The picture as a BMP file.
fn bitmap(c: &Canvas) -> Vec<u8> {
    let mut b = b"BM".to_vec();
    for v in [54 + c.px.len() as i32, 0, 54, 40, c.w as i32, -(c.h as i32), 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        b.extend(v.to_le_bytes());
    }
    b.extend(&c.px);
    b
}

fn act(me: &Identity, addr: &str, dir: &str, secs: f64, scan: u8) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let dir = PathBuf::from(dir);
    let (tx, mut rx, socket) = open(me, addr)?;
    let (mut screen, mut st) = (None::<Screen>, Stats::default());
    let (start, mut pressed) = (Instant::now(), false);
    while start.elapsed().as_secs_f64() < secs {
        match rx.recv()? {
            Msg::Screen { w, h } => screen = Some(Screen::new(w as usize, h as usize)?),
            Msg::Frame(f) => {
                screen.as_mut().ok_or_else(|| bad("frame before screen size"))?.show(&f, &mut st)?;
                tx.lock().unwrap().send(&Msg::Ack(f.id))?;
            }
            _ => {}
        }
        if !pressed && start.elapsed().as_secs_f64() > secs / 2.0 {
            pressed = true;
            if let Some(s) = &screen {
                std::fs::write(dir.join("before.bmp"), bitmap(&s.canvas))?;
            }
            for down in [true, false] {
                tx.lock().unwrap().send(&Msg::Key { scan, extended: false, down })?;
            }
        }
    }
    if let Some(s) = &screen {
        std::fs::write(dir.join("after.bmp"), bitmap(&s.canvas))?;
    }
    let _ = socket.shutdown(Shutdown::Both);
    Ok(())
}

fn hold(me: &Identity, addr: &str) -> Result<()> {
    let (tx, mut rx, _) = open(me, addr)?;
    tx.lock().unwrap().send(&Msg::Key { scan: 0x76, extended: false, down: true })?;
    loop {
        if let Msg::Frame(f) = rx.recv()? {
            tx.lock().unwrap().send(&Msg::Ack(f.id))?;
        }
    }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let dir = std::env::var_os("DESKWIRE_HOME").map(PathBuf::from).ok_or("set DESKWIRE_HOME to a folder for the test keys")?;
    let me = Identity::load(&dir)?;
    unsafe {
        // Without this, Windows reports pointer positions in scaled units.
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    match a[..] {
        ["pair", addr, code] => {
            pair(TcpStream::connect(addr)?, &me, code)?;
            println!("paired");
        }
        ["run", addr, label, secs] => run(&me, addr, label, secs.parse()?, None)?,
        ["run", addr, label, secs, mbps] => run(&me, addr, label, secs.parse()?, Some(mbps.parse()?))?,
        ["input", addr] => input(&me, addr)?,
        ["get", addr, dir] => get(&me, addr, dir, None)?,
        ["get", addr, dir, mbps] => get(&me, addr, dir, Some(mbps.parse()?))?,
        ["put", addr, path] => put(&me, addr, path)?,
        ["watch", addr, seconds] => watch(&me, addr, seconds.parse()?)?,
        ["act", addr, dir, seconds, scan] => act(&me, addr, dir, seconds.parse()?, u8::from_str_radix(scan, 16)?)?,
        ["hold", addr] => hold(&me, addr)?,
        _ => return Err("usage: pair ADDR CODE | run ADDR LABEL SECONDS [MBPS] | input ADDR".into()),
    }
    Ok(())
}
