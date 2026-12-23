//! Watches and sets this computer's clipboard for a session.
//!
//! The clipboard belongs to the signed-in user, and Windows does not tell the
//! system account when it changes. So the service leaves it to a helper: this
//! same program, running as the user, connected by two pipes.

use crate::{clipboard, service, user};
use std::{
    ffi::OsString,
    fs::File,
    io::{Error, ErrorKind, Read, Result, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::OwnedHandle,
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::Duration,
};

/// Uses the helper without the service too, for tests.
pub static TEST_HELPER: AtomicBool = AtomicBool::new(false);

/// Largest message between the two, well above the clipboard limits.
const MAX: usize = 64 << 20;

#[derive(Debug, PartialEq)]
pub enum Copied {
    /// Something new was copied. What it was may follow.
    Changed,
    Files(Vec<PathBuf>),
    Text(String),
    Failed(String),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The clipboard as this program sees it.
struct Direct {
    /// Version we set ourselves, so it is not echoed back. Held while the
    /// clipboard and this change together.
    own: Mutex<u32>,
}

impl Direct {
    fn new() -> Self {
        Self { own: Mutex::new(clipboard::version()) }
    }

    fn set(&self, what: &Copied) -> Result<()> {
        let mut own = lock(&self.own);
        let r = match what {
            Copied::Files(p) => clipboard::write_files(p),
            Copied::Text(t) => clipboard::write(t),
            _ => Ok(()),
        };
        *own = clipboard::version();
        r.map_err(Error::other)
    }

    fn watch(&self, open: impl Fn() -> bool, tell: impl Fn(Copied)) {
        let mut seen = clipboard::version();
        while open() {
            thread::sleep(Duration::from_millis(100));
            let own = lock(&self.own);
            let v = clipboard::version();
            let ours = v == *own;
            drop(own);
            if v == seen {
                continue;
            }
            seen = v;
            tell(Copied::Changed);
            if ours {
                continue;
            }
            if clipboard::has_files() {
                tell(match clipboard::read_files() {
                    Some(p) if !p.is_empty() => Copied::Files(p),
                    _ => Copied::Failed("could not read which files were copied".into()),
                });
            } else if let Some(text) = clipboard::read() {
                tell(Copied::Text(text));
            }
        }
    }
}

/// Paths as UTF-16, each ending with a zero.
fn pack(paths: &[PathBuf]) -> Vec<u8> {
    paths.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0])).flat_map(u16::to_le_bytes).collect()
}

fn unpack(b: &[u8]) -> Vec<PathBuf> {
    let wide: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    wide.split(|&c| c == 0).filter(|p| !p.is_empty()).map(|p| OsString::from_wide(p).into()).collect()
}

fn encode(c: &Copied) -> Vec<u8> {
    let (kind, body) = match c {
        Copied::Changed => (b'C', Vec::new()),
        Copied::Files(p) => (b'F', pack(p)),
        Copied::Text(t) => (b'T', t.clone().into_bytes()),
        Copied::Failed(e) => (b'E', e.clone().into_bytes()),
    };
    let mut b = vec![kind];
    b.extend((body.len() as u32).to_le_bytes());
    b.extend(body);
    b
}

fn decode(from: &mut impl Read) -> Result<Copied> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let n = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if n > MAX {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut body = vec![0; n];
    from.read_exact(&mut body)?;
    let text = |b| String::from_utf8_lossy(b).into_owned();
    match head[0] {
        b'C' => Ok(Copied::Changed),
        b'F' => Ok(Copied::Files(unpack(&body))),
        b'T' => Ok(Copied::Text(text(&body))),
        b'E' => Ok(Copied::Failed(text(&body))),
        _ => Err(ErrorKind::InvalidData.into()),
    }
}

/// The helper: sets what arrives on standard input, and writes what is
/// copied to standard output. Ends when either closes.
pub fn run_helper() {
    let here = Arc::new(Direct::new());
    let tell = |c: Copied| {
        let mut o = std::io::stdout().lock();
        if o.write_all(&encode(&c)).and_then(|_| o.flush()).is_err() {
            std::process::exit(0);
        }
    };
    let h = here.clone();
    thread::spawn(move || {
        let mut from = std::io::stdin().lock();
        while let Ok(c) = decode(&mut from) {
            if let Err(e) = h.set(&c) {
                tell(Copied::Failed(format!("could not set the clipboard: {e}")));
            }
        }
        std::process::exit(0);
    });
    here.watch(|| true, tell);
}

/// A running helper.
pub struct Helper {
    pub input: File,
    pub output: File,
    /// Ends it, if closing `input` did not.
    pub end: Box<dyn FnOnce() + Send>,
}

fn start_helper() -> Result<Helper> {
    if service::active() {
        return user::start_helper().map_err(Error::other);
    }
    let mut c = Command::new(std::env::current_exe()?)
        .arg("--clipboard")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(0x0800_0000)
        .spawn()?;
    let (i, o) = (c.stdin.take().unwrap(), c.stdout.take().unwrap());
    let end = Box::new(move || {
        thread::sleep(Duration::from_millis(300));
        let _ = c.kill();
        let _ = c.wait();
    });
    Ok(Helper { input: OwnedHandle::from(i).into(), output: OwnedHandle::from(o).into(), end })
}

#[derive(Default)]
struct Link {
    to: Option<File>,
    /// Set before the helper was ready.
    waiting: Option<Vec<u8>>,
}

enum Kind {
    Direct(Direct),
    Helper(Mutex<Link>),
}

/// The clipboard, for as long as one session lasts.
pub struct Clip(Kind);

impl Clip {
    pub fn new() -> Self {
        Self(if service::active() || TEST_HELPER.load(SeqCst) { Kind::Helper(Mutex::default()) } else { Kind::Direct(Direct::new()) })
    }

    /// Changes the clipboard without reporting the change back.
    pub fn set(&self, what: Copied) {
        match &self.0 {
            Kind::Direct(d) => {
                if let Err(e) = d.set(&what) {
                    crate::log!("clipboard: {e}");
                }
            }
            Kind::Helper(l) => {
                let (mut l, b) = (lock(l), encode(&what));
                let sent = l.to.as_mut().is_some_and(|f| f.write_all(&b).is_ok());
                if !sent {
                    l.waiting = Some(b);
                }
            }
        }
    }

    /// Ends `watch`, once `open` is false.
    pub fn close(&self) {
        if let Kind::Helper(l) = &self.0 {
            lock(l).to = None;
        }
    }

    /// Reports what is copied here until `open` is false.
    pub fn watch(&self, open: impl Fn() -> bool, tell: impl Fn(Copied)) {
        let link = match &self.0 {
            Kind::Direct(d) => return d.watch(open, tell),
            Kind::Helper(l) => l,
        };
        let mut told = String::new();
        while open() {
            let why = match start_helper() {
                Ok(h) => {
                    let mut from = h.output;
                    {
                        let mut l = lock(link);
                        let mut to = h.input;
                        if let Some(b) = l.waiting.take() {
                            let _ = to.write_all(&b);
                        }
                        // `close` may have run while the helper was starting.
                        l.to = open().then_some(to);
                    }
                    let e = loop {
                        match decode(&mut from) {
                            Ok(c) => tell(c),
                            Err(e) => break e,
                        }
                    };
                    lock(link).to = None;
                    (h.end)();
                    format!("the clipboard helper ended ({e})")
                }
                // Such as when nobody is signed in yet.
                Err(e) => format!("copying waits for the clipboard helper ({e})"),
            };
            if open() {
                if why != told {
                    crate::log!("{why}");
                    told = why;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_pipe() {
        let odd = OsString::from_wide(&[67, 58, 92, 0xD800]);
        let all = [
            Copied::Changed,
            Copied::Files(vec![r"C:\a b\é字.txt".into(), odd.into()]),
            Copied::Text("two\nlines ✓".into()),
            Copied::Text(String::new()),
            Copied::Failed("no".into()),
        ];
        let b: Vec<u8> = all.iter().flat_map(encode).collect();
        let mut from = &b[..];
        for c in &all {
            assert_eq!(&decode(&mut from).unwrap(), c);
        }
        assert!(decode(&mut from).is_err());
        assert!(decode(&mut &[b'T', 255, 255, 255, 255][..]).is_err());
        assert!(decode(&mut &[b'?', 0, 0, 0, 0][..]).is_err());
    }
}
