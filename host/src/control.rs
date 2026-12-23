//! How Deskwire's window talks to the service, through a named pipe.
//!
//! Any program the user runs can connect, so it only reveals what the window
//! shows. Pairing would let a program control the whole computer, so it needs
//! an administrator.

use crate::{
    logbook,
    server::{Device, Server},
    service::security,
};
use std::{
    fs::{File, OpenOptions},
    io::{Error, ErrorKind, Read, Result, Write},
    net::SocketAddr,
    os::windows::{fs::OpenOptionsExt, io::FromRawHandle},
    sync::Arc,
    thread,
    time::Duration,
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{CloseHandle, BOOL, ERROR_PIPE_CONNECTED, HANDLE},
        Security::{CheckTokenMembership, CreateWellKnownSid, RevertToSelf, WinBuiltinAdministratorsSid, PSID, TOKEN_QUERY},
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX},
        System::{
            Pipes::{ConnectNamedPipe, CreateNamedPipeW, ImpersonateNamedPipeClient, PIPE_REJECT_REMOTE_CLIENTS},
            Threading::{GetCurrentThread, OpenThreadToken},
        },
    },
};

const PIPE: &str = r"\\.\pipe\deskwire-service";
/// Read and write, but not the right to add a pipe of the same name.
const ACCESS: u32 = 0x12019B;
/// The service may see who connects, but not act as them.
const IDENTIFY_ONLY: u32 = 0x10000;

/// What the window shows.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Status {
    pub addr: Option<SocketAddr>,
    pub devices: Vec<Device>,
    /// Seconds left, and the code if this program may show it.
    pub pairing: Option<(u64, Option<String>)>,
    pub just_paired: Option<SocketAddr>,
    /// How many devices are paired.
    pub paired: usize,
}

impl Status {
    /// Leaves out the pairing code.
    fn encode(&self) -> String {
        let mut s = String::new();
        let mut line = |k: &str, v: String| s.extend([k, " ", &v, "\n"]);
        if let Some(a) = self.addr {
            line("addr", a.to_string());
        }
        for d in &self.devices {
            line("device", format!("{} {}", d.addr, d.since));
        }
        if let Some((left, _)) = self.pairing {
            line("pairing", left.to_string());
        }
        if let Some(a) = self.just_paired {
            line("just_paired", a.to_string());
        }
        line("paired", self.paired.to_string());
        s
    }

    /// Returns the status, new log lines and the total number of lines.
    fn decode(text: &str) -> Option<(Self, Vec<String>, usize)> {
        let (mut s, mut log, mut total) = (Self::default(), Vec::new(), None);
        for l in text.lines() {
            let (k, v) = l.split_once(' ')?;
            match k {
                "addr" => s.addr = Some(v.parse().ok()?),
                "device" => {
                    let (addr, since) = v.split_once(' ')?;
                    s.devices.push(Device { addr: addr.parse().ok()?, since: since.into() });
                }
                "pairing" => s.pairing = Some((v.parse().ok()?, None)),
                "just_paired" => s.just_paired = Some(v.parse().ok()?),
                "paired" => s.paired = v.parse().ok()?,
                "log" => log.push(v.into()),
                "total" => total = Some(v.parse().ok()?),
                _ => {}
            }
        }
        Some((s, log, total?))
    }
}

/// Asks the service for its status and the log lines after the first `seen`.
pub fn status(seen: usize) -> Result<(Status, Vec<String>, usize)> {
    Status::decode(&ask(PIPE, &format!("status {seen}"))?).ok_or_else(|| Error::other("the service gave an unknown answer"))
}

/// Opens pairing and returns the code. Only works as administrator.
pub fn pair() -> Result<String> {
    let r = ask(PIPE, "pair")?;
    r.trim().strip_prefix("code ").map(Into::into).ok_or_else(|| ErrorKind::PermissionDenied.into())
}

fn ask(pipe: &str, question: &str) -> Result<String> {
    let mut f = OpenOptions::new().access_mode(ACCESS).security_qos_flags(IDENTIFY_ONLY).open(pipe)?;
    writeln!(f, "{question}")?;
    let mut s = String::new();
    match f.read_to_string(&mut s) {
        // How a pipe reports its end.
        Err(e) if e.kind() == ErrorKind::BrokenPipe && !s.is_empty() => Ok(s),
        r => r.map(|_| s),
    }
}

/// Answers questions from now on.
pub fn serve(server: Arc<Server>) {
    thread::spawn(move || listen(PIPE, move |question, admin| answer(&server, question, admin)));
}

fn answer(server: &Server, question: &str, admin: bool) -> String {
    if question == "pair" {
        return if admin { format!("code {}\n", server.open_pairing()) } else { "refused\n".into() };
    }
    let Some(seen) = question.strip_prefix("status ").and_then(|n| n.parse().ok()) else { return "unknown\n".into() };
    let (lines, total) = logbook::since(seen);
    let log: String = lines.iter().flat_map(|l| l.lines()).map(|l| format!("log {l}\n")).collect();
    format!("{}{log}total {total}\n", server.status().encode())
}

fn listen(name: &str, answer: impl Fn(&str, bool) -> String + Send + Sync + 'static) {
    let answer = Arc::new(answer);
    // Whoever runs this (OW), the system, administrators, and people signed
    // in to this computer.
    let sa = security(&format!("D:P(A;;GA;;;OW)(A;;GA;;;SY)(A;;GA;;;BA)(A;;{ACCESS:#x};;;IU)"), false).expect("a valid description");
    let mut first = FILE_FLAG_FIRST_PIPE_INSTANCE;
    let mut told = false;
    loop {
        // Refusing to share the name means no other program can pose as us.
        let h = unsafe { CreateNamedPipeW(&HSTRING::from(name), PIPE_ACCESS_DUPLEX | first, PIPE_REJECT_REMOTE_CLIENTS, 16, 65536, 1024, 0, Some(&sa)) };
        if h.is_invalid() {
            if !std::mem::replace(&mut told, true) {
                crate::log!("the window cannot connect: {}", Error::last_os_error());
            }
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        first = Default::default();
        if let Err(e) = unsafe { ConnectNamedPipe(h, None) } {
            if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
                let _ = unsafe { CloseHandle(h) };
                continue;
            }
        }
        let (h, answer) = (h.0 as usize, answer.clone());
        thread::spawn(move || {
            let mut f = unsafe { File::from_raw_handle(h as *mut _) };
            let h = HANDLE(h as *mut _);
            if let Some(q) = read_question(&mut f) {
                // The answer stays readable after this end closes.
                let _ = f.write_all(answer(&q, unsafe { is_admin(h) }).as_bytes());
            }
        });
    }
}

fn read_question(f: &mut File) -> Option<String> {
    let (mut q, mut b) = (Vec::new(), [0]);
    while q.len() < 64 {
        f.read_exact(&mut b).ok()?;
        if b[0] == b'\n' {
            return String::from_utf8(q).ok();
        }
        q.push(b[0]);
    }
    None
}

/// Whether the program at the other end was started as administrator. An
/// administrator's ordinary programs do not count.
unsafe fn is_admin(pipe: HANDLE) -> bool {
    if ImpersonateNamedPipeClient(pipe).is_err() {
        return false;
    }
    let mut token = HANDLE::default();
    let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
    if RevertToSelf().is_err() {
        std::process::abort();
    }
    if opened.is_err() {
        return false;
    }
    let (mut b, mut yes) = ([0u64; 9], BOOL(0));
    let mut n = std::mem::size_of_val(&b) as u32;
    let sid = PSID(b.as_mut_ptr() as *mut _);
    let r = CreateWellKnownSid(WinBuiltinAdministratorsSid, PSID::default(), sid, &mut n).and_then(|_| CheckTokenMembership(token, sid, &mut yes));
    let _ = CloseHandle(token);
    r.is_ok() && yes.as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::IsUserAnAdmin;

    #[test]
    fn status_survives_the_trip_without_the_code() {
        let a = |s: &str| s.parse().unwrap();
        let mut s = Status {
            addr: Some(a("0.0.0.0:47800")),
            devices: vec![Device { addr: a("10.0.0.2:5000"), since: "10:11:12".into() }],
            pairing: Some((590, Some("SECRET".into()))),
            just_paired: Some(a("10.0.0.3:1")),
            paired: 2,
        };
        let text = s.encode() + "log 10:11:12  hello there\ntotal 7\n";
        assert!(!text.contains("SECRET"));
        s.pairing = Some((590, None));
        assert_eq!(Status::decode(&text), Some((s, vec!["10:11:12  hello there".into()], 7)));
        assert_eq!(Status::decode("addr nonsense\n"), None);
        assert_eq!(Status::decode("addr 1.2.3.4:5\n"), None);
    }

    #[test]
    fn pipe_tells_administrators_apart() {
        let name = format!(r"\\.\pipe\deskwire-test-{}", std::process::id());
        let n = name.clone();
        thread::spawn(move || listen(&n, |q, admin| format!("{q} {admin}\n{}", "x".repeat(200_000))));
        let expect = format!("hello {}\n", unsafe { IsUserAnAdmin() }.as_bool());
        for _ in 0..5 {
            let mut r = Err(ErrorKind::NotFound.into());
            for _ in 0..100 {
                r = ask(&name, "hello");
                if r.is_ok() {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let r = r.unwrap();
            assert!(r.starts_with(&expect), "{}", &r[..20]);
            assert_eq!(r.len(), expect.len() + 200_000);
        }
    }
}
