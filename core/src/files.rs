//! Copied files, in either direction. They are sent as soon as they are
//! copied, stored in a private folder on the other side, and then put on its
//! clipboard.

use crate::wire::{bad, Msg, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{mpsc, Condvar, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// Most that one copy may send.
pub const MAX_BYTES: u64 = 1 << 30;
pub const MAX_ITEMS: usize = 10_000;
const CHUNK: usize = 16 * 1024;
/// Unconfirmed bytes on the way. Small, so files barely delay the screen.
const WINDOW: usize = 64 * 1024;

/// A client that can receive files sends this as a ping. Older hosts just
/// answer it, and newer ones reply with `FilesOk`.
pub const HELLO: u32 = 0x454C_4946;

struct Item {
    from: PathBuf,
    /// Path below the copied folder, with `/` between names.
    to: String,
    dir: bool,
    size: u64,
}

/// What a message uses of the window. The receiver confirms this amount.
fn cost(m: &Msg) -> Option<usize> {
    match m {
        Msg::FileData(b) => Some(b.len()),
        Msg::FileEntry { path, .. } => Some(path.len() + 64),
        _ => None,
    }
}

/// Lists files and folders. Links are left out, so nothing outside the copied
/// folders is ever sent.
fn walk(paths: &[PathBuf]) -> Result<Vec<Item>> {
    let mut items: Vec<Item> = Vec::new();
    let mut todo: Vec<(PathBuf, String)> = Vec::new();
    for p in paths.iter().rev() {
        let name = p.file_name().ok_or_else(|| bad("a whole drive cannot be copied"))?;
        todo.push((p.clone(), name.to_string_lossy().into()));
    }
    while let Some((from, to)) = todo.pop() {
        let m = fs::symlink_metadata(&from)?;
        if m.is_dir() {
            for e in fs::read_dir(&from)? {
                let e = e?;
                todo.push((e.path(), format!("{to}/{}", e.file_name().to_string_lossy())));
            }
        } else if !m.is_file() {
            continue;
        }
        items.push(Item { from, to, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() } });
        if items.len() > MAX_ITEMS {
            return Err(bad("more than 10,000 files were copied"));
        }
    }
    Ok(items)
}

/// Leaves out files that a clipboard still lists but that should not be sent:
/// deleted ones, and those in `received`, which came from the other side.
pub fn worth_sending(paths: Vec<PathBuf>, received: &Path) -> Vec<PathBuf> {
    let gone = |p: &Path| fs::symlink_metadata(p).is_err_and(|e| e.kind() == ErrorKind::NotFound);
    paths.into_iter().filter(|p| !p.starts_with(received) && !gone(p)).collect()
}

/// A size to show people.
pub fn size_text(bytes: u64) -> String {
    if bytes < 1 << 20 { format!("{} KB", bytes.div_ceil(1024)) } else { format!("{:.1} MB", bytes as f64 / 1048576.0) }
}

pub enum Sent {
    /// Sent once at the start, then whenever the percentage changes.
    Progress { percent: u8, total: u64 },
    Done { items: usize, bytes: u64 },
    TooBig(u64),
    /// Something else was copied, or the connection ended.
    Cancelled,
    Failed(std::io::Error),
}

#[derive(Default)]
struct OutState {
    next: Option<Vec<PathBuf>>,
    /// Changes when the current transfer is out of date.
    turn: u32,
    unconfirmed: usize,
    ready: bool,
    closed: bool,
}

/// Sends copied files, one copy at a time.
#[derive(Default)]
pub struct Outbox {
    state: Mutex<OutState>,
    changed: Condvar,
}

impl Outbox {
    fn change(&self, f: impl FnOnce(&mut OutState)) {
        f(&mut self.state.lock().unwrap());
        self.changed.notify_all();
    }

    /// The other side can receive files.
    pub fn ready(&self) {
        self.change(|s| s.ready = true);
    }

    /// Sends these instead of anything still being sent.
    pub fn offer(&self, paths: Vec<PathBuf>) {
        self.change(|s| {
            s.next = Some(paths);
            s.turn += 1;
        });
    }

    /// Stops sending, because something else was copied.
    pub fn cancel(&self) {
        self.change(|s| {
            s.next = None;
            s.turn += 1;
        });
    }

    pub fn confirmed(&self, n: u32) {
        self.change(|s| s.unconfirmed = s.unconfirmed.saturating_sub(n as usize));
    }

    pub fn close(&self) {
        self.change(|s| s.closed = true);
    }

    /// Runs until closed. `send` queues a message.
    pub fn run(&self, send: impl Fn(Msg), report: impl Fn(Sent)) {
        loop {
            let (paths, turn) = {
                let mut s = self.state.lock().unwrap();
                loop {
                    if s.closed {
                        return;
                    }
                    if s.ready {
                        if let Some(p) = s.next.take() {
                            break (p, s.turn);
                        }
                    }
                    s = self.changed.wait(s).unwrap();
                }
            };
            report(self.transfer(&paths, turn, &send, &report).unwrap_or_else(Sent::Failed));
        }
    }

    fn transfer(&self, paths: &[PathBuf], turn: u32, send: &impl Fn(Msg), report: &impl Fn(Sent)) -> Result<Sent> {
        let items = walk(paths)?;
        let bytes: u64 = items.iter().map(|i| i.size).sum();
        if bytes > MAX_BYTES {
            send(Msg::FilesTooBig(bytes));
            return Ok(Sent::TooBig(bytes));
        }
        send(Msg::FilesStart { bytes });
        report(Sent::Progress { percent: 0, total: bytes });
        let (mut sent, mut last) = (0, 0);
        let r = self.contents(&items, turn, send, |n| {
            sent += n;
            let percent = (sent * 100 / bytes.max(1)) as u8;
            if percent != last {
                last = percent;
                report(Sent::Progress { percent, total: bytes });
            }
        });
        send(Msg::FilesEnd(matches!(r, Ok(true))));
        Ok(if r? { Sent::Done { items: items.len(), bytes } } else { Sent::Cancelled })
    }

    /// Returns false if the transfer went out of date.
    fn contents(&self, items: &[Item], turn: u32, send: &impl Fn(Msg), mut sent: impl FnMut(u64)) -> Result<bool> {
        let mut buf = vec![0; CHUNK];
        for i in items {
            if !self.put(Msg::FileEntry { path: i.to.clone(), dir: i.dir, size: i.size }, turn, send) {
                return Ok(false);
            }
            if i.dir {
                continue;
            }
            let mut f = File::open(&i.from)?;
            let mut left = i.size;
            while left > 0 {
                let n = left.min(CHUNK as u64) as usize;
                f.read_exact(&mut buf[..n])?;
                if !self.put(Msg::FileData(buf[..n].to_vec()), turn, send) {
                    return Ok(false);
                }
                left -= n as u64;
                sent(n as u64);
            }
        }
        Ok(true)
    }

    /// Sends once there is room in the window.
    fn put(&self, m: Msg, turn: u32, send: &impl Fn(Msg)) -> bool {
        let n = cost(&m).unwrap_or(0);
        let mut s = self.state.lock().unwrap();
        while !s.closed && s.turn == turn && s.unconfirmed > 0 && s.unconfirmed + n > WINDOW {
            s = self.changed.wait(s).unwrap();
        }
        if s.closed || s.turn != turn {
            return false;
        }
        s.unconfirmed += n;
        drop(s);
        send(m);
        true
    }
}

/// Makes a name from another computer safe to create here.
fn clean(name: &str, windows: bool) -> Result<String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(bad("a file has an unsafe name"));
    }
    let bad_char = |c: char| c == '/' || c == '\\' || c == '\0' || windows && (c < ' ' || r#":*?"<>|"#.contains(c));
    let mut s: String = name.chars().map(|c| if bad_char(c) { '_' } else { c }).collect();
    if windows {
        if s.ends_with(['.', ' ']) {
            s.push('_');
        }
        // Windows treats these as devices, whatever follows the first dot.
        let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n));
        if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) || numbered("COM") || numbered("LPT") {
            s.insert(0, '_');
        }
    }
    Ok(s)
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Sent once at the start, then whenever the percentage changes.
    Progress { percent: u8, total: u64 },
    /// Ready for the clipboard.
    Done(Vec<PathBuf>),
    TooBig(u64),
    Failed(String),
}

struct Incoming {
    folder: PathBuf,
    total: u64,
    got: u64,
    items: usize,
    percent: u8,
    /// The open file and how much of it is still to come.
    file: Option<(File, u64)>,
    /// What the user copied: files and folders at the top level.
    top: Vec<PathBuf>,
}

/// Stores received files in its own folder, keeping only the latest copy.
pub struct Inbox {
    dir: PathBuf,
    now: Option<Incoming>,
    last: Option<PathBuf>,
}

impl Inbox {
    /// `dir` belongs to the inbox: earlier contents are deleted.
    pub fn new(dir: PathBuf) -> Self {
        let _ = fs::remove_dir_all(&dir);
        Self { dir, now: None, last: None }
    }

    /// Handles messages until the connection ends. `confirm` answers with
    /// `FileAck`.
    pub fn run(&mut self, messages: mpsc::Receiver<Msg>, confirm: impl Fn(u32), event: impl Fn(Event)) {
        for m in messages {
            match self.take(&m) {
                Ok(Some(e)) => event(e),
                Ok(None) => {}
                Err(e) => {
                    self.abort();
                    event(Event::Failed(e.to_string()));
                }
            }
            if let Some(n) = cost(&m) {
                confirm(n as u32);
            }
        }
        self.abort();
    }

    fn abort(&mut self) {
        if let Some(i) = self.now.take() {
            drop(i.file);
            let _ = fs::remove_dir_all(i.folder);
        }
    }

    fn take(&mut self, m: &Msg) -> Result<Option<Event>> {
        match m {
            Msg::FilesTooBig(n) => return Ok(Some(Event::TooBig(*n))),
            Msg::FilesStart { bytes } => {
                self.abort();
                self.start(*bytes)?;
                return Ok(Some(Event::Progress { percent: 0, total: *bytes }));
            }
            _ => {}
        }
        // After a failure, the rest of that copy is ignored.
        let Some(i) = &mut self.now else { return Ok(None) };
        match m {
            Msg::FileEntry { path, dir, size } => i.entry(path, *dir, *size)?,
            Msg::FileData(b) => return i.data(b),
            Msg::FilesEnd(true) => {
                if i.file.is_some() || i.got != i.total {
                    return Err(bad("some of the copied files did not arrive"));
                }
                let i = self.now.take().unwrap();
                self.last = Some(i.folder);
                return Ok(Some(Event::Done(i.top)));
            }
            Msg::FilesEnd(false) => {
                self.abort();
                return Ok(Some(Event::Failed("copying was stopped on the other computer".into())));
            }
            _ => {}
        }
        Ok(None)
    }

    fn start(&mut self, total: u64) -> Result<()> {
        if total > MAX_BYTES {
            return Err(bad("the copied files are too large"));
        }
        // The previous copy stays, as it may still be being pasted.
        for e in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if Some(e.path()) != self.last {
                let _ = fs::remove_dir_all(e.path());
            }
        }
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let folder = self.dir.join(format!("{id:x}"));
        fs::create_dir_all(&folder)?;
        self.now = Some(Incoming { folder, total, got: 0, items: 0, percent: 0, file: None, top: Vec::new() });
        Ok(())
    }
}

impl Incoming {
    fn entry(&mut self, path: &str, dir: bool, size: u64) -> Result<()> {
        self.items += 1;
        if self.file.is_some() || self.items > MAX_ITEMS || size > self.total - self.got {
            return Err(bad("the copied files do not match their description"));
        }
        let names = path.split('/').map(|n| clean(n, cfg!(windows))).collect::<Result<Vec<_>>>()?;
        let (name, parents) = names.split_last().unwrap();
        let mut at = self.folder.clone();
        at.extend(parents);
        fs::create_dir_all(&at)?;
        let made = if dir {
            at.push(name);
            fs::create_dir_all(&at)?;
            at
        } else {
            let (file, made) = create(&at, name)?;
            self.file = (size > 0).then_some((file, size));
            made
        };
        if parents.is_empty() {
            self.top.push(made);
        }
        Ok(())
    }

    fn data(&mut self, b: &[u8]) -> Result<Option<Event>> {
        let Some((f, left)) = self.file.as_mut().filter(|f| b.len() as u64 <= f.1) else {
            return Err(bad("a file is longer than expected"));
        };
        f.write_all(b)?;
        *left -= b.len() as u64;
        if *left == 0 {
            self.file = None;
        }
        self.got += b.len() as u64;
        let percent = (self.got * 100 / self.total.max(1)) as u8;
        Ok((std::mem::replace(&mut self.percent, percent) != percent).then_some(Event::Progress { percent, total: self.total }))
    }
}

/// Creates a new file, numbering it if the name is taken.
fn create(dir: &Path, name: &str) -> Result<(File, PathBuf)> {
    for n in 1..100 {
        let p = dir.join(match (n, name.rsplit_once('.')) {
            (1, _) => name.to_string(),
            (_, Some((stem, ext))) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{name} ({n})"),
        });
        match OpenOptions::new().write(true).create_new(true).open(&p) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            r => return Ok((r?, p)),
        }
    }
    Err(bad("too many files have the same name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread, time::Duration};

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("deskwire-files-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn feed(inbox: &mut Inbox, m: Vec<Msg>) -> Vec<Event> {
        let (tx, rx) = mpsc::channel();
        m.into_iter().for_each(|m| tx.send(m).unwrap());
        drop(tx);
        let events = Mutex::new(Vec::new());
        inbox.run(rx, |_| {}, |e| {
            if !matches!(e, Event::Progress { .. }) {
                events.lock().unwrap().push(e)
            }
        });
        events.into_inner().unwrap()
    }

    #[test]
    fn folders_and_files_arrive_intact() {
        let d = folder("copy");
        let src = d.join("src");
        fs::create_dir_all(src.join("deep/empty")).unwrap();
        let big: Vec<u8> = (0..300_000u32).map(|v| (v * 7) as u8).collect();
        fs::write(src.join("deep/big.bin"), &big).unwrap();
        fs::write(src.join("zero.txt"), "").unwrap();
        fs::write(d.join("note é.txt"), "hello").unwrap();

        let outbox = Arc::new(Outbox::default());
        outbox.ready();
        outbox.offer(vec![src, d.join("note é.txt")]);
        let (tx, rx) = mpsc::channel();
        let (o, o2) = (outbox.clone(), outbox.clone());
        let sender = thread::spawn(move || {
            let seen = Mutex::new(Vec::new());
            o.run(|m| tx.send(m).unwrap(), |s| match s {
                Sent::Progress { percent, total: 300_005 } => seen.lock().unwrap().push(percent),
                s => assert!(matches!(s, Sent::Done { items: 6, bytes: 300_005 })),
            });
            seen.into_inner().unwrap()
        });
        let mut inbox = Inbox::new(d.join("in"));
        let top = Mutex::new(Vec::new());
        let seen = Mutex::new(Vec::new());
        inbox.run(rx, |n| o2.confirmed(n), |e| {
            match e {
                Event::Progress { percent, .. } => seen.lock().unwrap().push(percent),
                Event::Done(t) => {
                    *top.lock().unwrap() = t;
                    o2.close();
                }
                e => panic!("{e:?}"),
            }
        });
        // Both sides count up from 0 to 100.
        for seen in [sender.join().unwrap(), seen.into_inner().unwrap()] {
            assert!(seen[0] == 0 && seen.last() == Some(&100) && seen.is_sorted(), "{seen:?}");
        }
        let top = top.into_inner().unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(fs::read(top[0].join("deep/big.bin")).unwrap(), big);
        assert!(top[0].join("deep/empty").is_dir() && top[0].join("zero.txt").is_file());
        assert_eq!(fs::read_to_string(&top[1]).unwrap(), "hello");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn nothing_is_written_outside_the_folder() {
        let d = folder("escape");
        let mut inbox = Inbox::new(d.join("in"));
        for path in ["../evil", "a/../../evil", "/evil", "a//b", ".", ""] {
            let e = feed(&mut inbox, vec![Msg::FilesStart { bytes: 0 }, Msg::FileEntry { path: path.into(), dir: false, size: 0 }, Msg::FilesEnd(true)]);
            assert!(matches!(e[..], [Event::Failed(_)]), "{path}: {e:?}");
        }
        assert!(!d.join("evil").exists() && !d.join("in/evil").exists());
        assert_eq!(clean("..\\evil", true).unwrap(), ".._evil");
        for (name, safe) in [("con.txt", "_con.txt"), ("COM1", "_COM1"), ("a:b?.txt", "a_b_.txt"), ("end. ", "end. _"), ("console.txt", "console.txt")] {
            assert_eq!(clean(name, true).unwrap(), safe);
        }
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn wrong_sizes_and_stopped_copies_are_refused() {
        let d = folder("sizes");
        let mut inbox = Inbox::new(d.join("in"));
        let entry = |size| Msg::FileEntry { path: "a".into(), dir: false, size };
        for m in [
            vec![Msg::FilesStart { bytes: 5 }, entry(6)],
            vec![Msg::FilesStart { bytes: 5 }, entry(5), Msg::FileData(vec![0; 6])],
            vec![Msg::FilesStart { bytes: 5 }, entry(5), Msg::FilesEnd(true)],
            vec![Msg::FilesStart { bytes: 5 }, entry(5), Msg::FilesEnd(false)],
            vec![Msg::FilesStart { bytes: MAX_BYTES + 1 }],
        ] {
            assert!(matches!(feed(&mut inbox, m)[..], [Event::Failed(_)]));
        }
        // Nothing half-finished is left behind.
        assert_eq!(fs::read_dir(d.join("in")).unwrap().count(), 0);
        // Names that become equal are numbered.
        let e = feed(&mut inbox, vec![Msg::FilesStart { bytes: 0 }, entry(0), entry(0), Msg::FilesEnd(true)]);
        let [Event::Done(top)] = &e[..] else { panic!("{e:?}") };
        assert!(top[0].ends_with("a") && top[1].ends_with("a (2)"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn leftovers_on_the_clipboard_are_not_sent_back() {
        let d = folder("leftovers");
        let received = d.join("received");
        let (mine, theirs) = (d.join("mine"), received.join("1/theirs"));
        fs::create_dir_all(received.join("1")).unwrap();
        fs::write(&mine, "a").unwrap();
        fs::write(&theirs, "b").unwrap();
        let copied = vec![mine.clone(), theirs.clone(), d.join("deleted")];
        assert_eq!(worth_sending(copied, &received), [mine]);
        // Starting again deletes what was received, but not the clipboard.
        Inbox::new(received);
        assert!(worth_sending(vec![theirs], &d.join("elsewhere")).is_empty());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_new_copy_replaces_a_stuck_one() {
        let d = folder("cancel");
        fs::write(d.join("large"), vec![1; 500_000]).unwrap();
        let outbox = Arc::new(Outbox::default());
        outbox.ready();
        outbox.offer(vec![d.join("large")]);
        let (tx, rx) = mpsc::channel();
        let o = outbox.clone();
        let t = thread::spawn(move || o.run(|_| {}, |s| {
            if !matches!(s, Sent::Progress { .. }) {
                tx.send(matches!(s, Sent::Cancelled)).unwrap()
            }
        }));
        // Nothing confirms, so it stops at the window until cancelled.
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        outbox.cancel();
        assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap());
        outbox.close();
        t.join().unwrap();
        fs::remove_dir_all(d).unwrap();
    }
}
