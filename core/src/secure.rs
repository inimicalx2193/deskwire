//! Encryption and pairing, using the Noise protocol framework.
//!
//! Pairing (once): XXpsk3, keyed by a random 78-bit code shown on the host.
//! Both sides then store each other's public key.
//! Sessions: IK, where the client already knows the host's key and the host
//! accepts only keys it has stored.

use crate::wire::{bad, Msg, Result};
use blake2::{Blake2s256, Digest};
use snow::{Builder, HandshakeState, StatelessTransportState};
use std::{
    fs,
    io::{Error, ErrorKind, Read, Write},
    net::{IpAddr, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const PAIR: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";
const SESSION: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"deskwire 1";
const RECORD: usize = 65535;
const TAG: usize = 16;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

fn noise(_: snow::Error) -> std::io::Error {
    bad("encryption check failed")
}

pub type Key = [u8; 32];

fn hex(b: &[u8]) -> String {
    b.iter().map(|v| format!("{v:02x}")).collect()
}

fn unhex(s: &str) -> Option<Key> {
    let s = s.trim();
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut k = [0; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(k)
}

/// This device's keys and the devices it trusts, kept in one folder.
#[derive(Clone)]
pub struct Identity {
    dir: PathBuf,
    private: Key,
    pub public: Key,
}

impl Identity {
    pub fn load(dir: &Path) -> Result<Self> {
        let file = dir.join("identity");
        if let Ok(s) = fs::read_to_string(&file) {
            let mut l = s.lines().map(unhex);
            if let (Some(Some(private)), Some(Some(public))) = (l.next(), l.next()) {
                return Ok(Self { dir: dir.into(), private, public });
            }
            return Err(bad("the identity file is damaged"));
        }
        fs::create_dir_all(dir)?;
        let k = Builder::new(SESSION.parse().map_err(noise)?).generate_keypair().map_err(noise)?;
        let (private, public): (Key, Key) = (k.private.try_into().unwrap(), k.public.try_into().unwrap());
        write_private(&file, &format!("{}\n{}\n", hex(&private), hex(&public)))?;
        Ok(Self { dir: dir.into(), private, public })
    }

    pub fn trusted(&self) -> Vec<Key> {
        let s = fs::read_to_string(self.dir.join("trusted")).unwrap_or_default();
        s.lines().filter_map(unhex).collect()
    }

    /// The host a client last paired with, as (address, key).
    pub fn host(&self) -> Option<(String, Key)> {
        let s = fs::read_to_string(self.dir.join("host")).ok()?;
        let (addr, key) = s.trim().split_once('\n')?;
        Some((addr.to_string(), unhex(key)?))
    }

    pub fn set_host(&self, addr: &str, key: &Key) -> Result<()> {
        write_private(&self.dir.join("host"), &format!("{addr}\n{}\n", hex(key)))
    }

    pub fn forget_host(&self) -> Result<()> {
        fs::remove_file(self.dir.join("host"))
    }
    fn trust(&self, k: Key) -> Result<()> {
        let mut all = self.trusted();
        if !all.contains(&k) {
            all.push(k);
        }
        let s: String = all.iter().map(|k| hex(k) + "\n").collect();
        write_private(&self.dir.join("trusted"), &s)
    }
}

/// Replaces a file, readable only by its owner where that needs setting.
fn write_private(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("new");
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(&tmp)?.write_all(text.as_bytes())?;
    fs::rename(tmp, path)
}

/// Leaves out 0, 1, I, L, O and U, which are easily misread.
const LETTERS: &[u8; 30] = b"ABCDEFGHJKMNPQRSTVWXYZ23456789";

/// About 78 random bits, long enough that a recorded pairing cannot be guessed.
pub fn new_code() -> String {
    let mut c: Vec<char> = Vec::new();
    while c.len() < 16 {
        let mut b = [0u8; 1];
        getrandom::getrandom(&mut b).expect("the system random source failed");
        // Skipping the last two values keeps every letter equally likely.
        c.extend(LETTERS.get((b[0] & 31) as usize).map(|&v| v as char));
    }
    c.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join("-")
}

fn code_key(code: &str) -> Key {
    let clean: String = code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    // Codes from older hosts can contain 0 and 1, often typed as letters.
    let clean = clean.replace('O', "0").replace(['I', 'L'], "1");
    Blake2s256::new().chain_update(b"deskwire pairing").chain_update(clean).finalize().into()
}

pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => match v.to_ipv4_mapped() {
            Some(v4) => is_local(v4.into()),
            None => v.is_loopback() || (v.segments()[0] & 0xFFC0) == 0xFE80 || (v.segments()[0] & 0xFE00) == 0xFC00,
        },
    }
}

fn send_step(s: &mut TcpStream, hs: &mut HandshakeState) -> Result<()> {
    let mut b = [0; 512];
    let n = hs.write_message(&[], &mut b[2..]).map_err(noise)?;
    b[..2].copy_from_slice(&(n as u16).to_le_bytes());
    s.write_all(&b[..n + 2])
}

fn recv_step(s: &mut TcpStream, hs: &mut HandshakeState) -> Result<()> {
    let mut n = [0; 2];
    s.read_exact(&mut n)?;
    let n = u16::from_le_bytes(n) as usize;
    let mut b = [0; 510];
    let b = b.get_mut(..n).ok_or_else(|| bad("handshake too long"))?;
    s.read_exact(b)?;
    hs.read_message(b, &mut [0; 512]).map_err(noise)?;
    Ok(())
}

fn builder<'a>(pattern: &str, me: &'a Identity) -> Result<Builder<'a>> {
    Ok(Builder::new(pattern.parse().map_err(noise)?).local_private_key(&me.private).prologue(PROLOGUE))
}

fn remote(hs: &HandshakeState) -> Result<Key> {
    hs.get_remote_static().and_then(|k| k.try_into().ok()).ok_or_else(|| bad("the other side sent no key"))
}

pub enum Accepted {
    Paired,
    Session(Sender, Receiver),
}

/// Host side. `code` is the pairing code while pairing is allowed.
pub fn accept(mut s: TcpStream, me: &Identity, code: Option<&str>) -> Result<Accepted> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut kind = [0];
    s.read_exact(&mut kind)?;
    match kind[0] {
        b'P' => {
            let psk = code_key(code.ok_or_else(|| bad("pairing is not open"))?);
            let mut hs = builder(PAIR, me)?.psk(3, &psk).build_responder().map_err(noise)?;
            recv_step(&mut s, &mut hs)?;
            send_step(&mut s, &mut hs)?;
            recv_step(&mut s, &mut hs)?;
            me.trust(remote(&hs)?)?;
            s.write_all(&[1])?;
            Ok(Accepted::Paired)
        }
        b'S' => {
            let mut hs = builder(SESSION, me)?.build_responder().map_err(noise)?;
            recv_step(&mut s, &mut hs)?;
            if !me.trusted().contains(&remote(&hs)?) {
                return Err(bad("this device is not paired"));
            }
            send_step(&mut s, &mut hs)?;
            let (tx, rx) = split(s, hs)?;
            Ok(Accepted::Session(tx, rx))
        }
        _ => Err(bad("not a Deskwire connection")),
    }
}

/// Client side: pairs with a host and returns its key.
pub fn pair(mut s: TcpStream, me: &Identity, code: &str) -> Result<Key> {
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.write_all(b"P")?;
    let psk = code_key(code);
    let mut hs = builder(PAIR, me)?.psk(3, &psk).build_initiator().map_err(noise)?;
    send_step(&mut s, &mut hs)?;
    recv_step(&mut s, &mut hs)?;
    send_step(&mut s, &mut hs)?;
    // The host closes the connection instead if the code was wrong.
    s.read_exact(&mut [0]).map_err(|_| bad("the host refused the pairing code"))?;
    let k = remote(&hs)?;
    me.trust(k)?;
    Ok(k)
}

/// Client side: opens a session with an already paired host. The error is
/// `PermissionDenied` if the host hangs up instead of answering, as it does
/// when it does not know this device, or has new keys itself.
pub fn connect(mut s: TcpStream, me: &Identity, host: &Key) -> Result<(Sender, Receiver)> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.write_all(b"S")?;
    let mut hs = builder(SESSION, me)?.remote_public_key(host).build_initiator().map_err(noise)?;
    send_step(&mut s, &mut hs)?;
    recv_step(&mut s, &mut hs).map_err(|e| match e.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted => {
            Error::new(ErrorKind::PermissionDenied, "that computer does not recognise this one")
        }
        _ => e,
    })?;
    split(s, hs)
}

fn split(s: TcpStream, hs: HandshakeState) -> Result<(Sender, Receiver)> {
    let st = Arc::new(hs.into_stateless_transport_mode().map_err(noise)?);
    let tx = Sender { s: s.try_clone()?, st: st.clone(), nonce: 0 };
    Ok((tx, Receiver { s, st, nonce: 0, buf: Vec::new(), limit: 64 << 20 }))
}

pub struct Sender {
    s: TcpStream,
    st: Arc<StatelessTransportState>,
    nonce: u64,
}

impl Sender {
    pub fn send(&mut self, m: &Msg) -> Result<()> {
        self.send_encoded(&m.encode())
    }

    pub fn send_encoded(&mut self, body: &[u8]) -> Result<()> {
        let mut plain = (body.len() as u32).to_le_bytes().to_vec();
        plain.extend(body);
        let mut out = Vec::with_capacity(plain.len() + plain.len() / 1000 + 64);
        for c in plain.chunks(RECORD - TAG) {
            let at = out.len();
            out.resize(at + 2 + c.len() + TAG, 0);
            let n = self.st.write_message(self.nonce, c, &mut out[at + 2..]).map_err(noise)?;
            out[at..at + 2].copy_from_slice(&(n as u16).to_le_bytes());
            self.nonce += 1;
        }
        self.s.write_all(&out)
    }

    /// A handle that can close the connection from another thread.
    pub fn socket(&self) -> Result<TcpStream> {
        self.s.try_clone()
    }
}

pub struct Receiver {
    s: TcpStream,
    st: Arc<StatelessTransportState>,
    nonce: u64,
    buf: Vec<u8>,
    /// Largest message accepted.
    pub limit: usize,
}

impl Receiver {
    pub fn recv(&mut self) -> Result<Msg> {
        self.recv_sized().map(|(m, _)| m)
    }

    /// Also returns the message size in bytes.
    pub fn recv_sized(&mut self) -> Result<(Msg, usize)> {
        loop {
            if let Some(n) = self.buf.first_chunk::<4>() {
                let n = u32::from_le_bytes(*n) as usize;
                if n > self.limit {
                    return Err(bad("message too long"));
                }
                if self.buf.len() >= n + 4 {
                    let m = Msg::decode(&self.buf[4..n + 4])?;
                    self.buf.drain(..n + 4);
                    return Ok((m, n));
                }
            }
            let mut n = [0; 2];
            self.s.read_exact(&mut n)?;
            let mut c = vec![0; u16::from_le_bytes(n) as usize];
            self.s.read_exact(&mut c)?;
            let at = self.buf.len();
            self.buf.resize(at + c.len(), 0);
            let n = self.st.read_message(self.nonce, &c, &mut self.buf[at..]).map_err(noise)?;
            self.buf.truncate(at + n);
            self.nonce += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn identity(name: &str) -> Identity {
        let d = std::env::temp_dir().join(format!("deskwire-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        Identity::load(&d).unwrap()
    }

    /// Runs the host side of one connection in the background.
    fn serve(host: &Identity, code: Option<&str>) -> (TcpStream, std::thread::JoinHandle<Result<Accepted>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (host, code) = (host.clone(), code.map(String::from));
        let t = std::thread::spawn(move || accept(l.accept().unwrap().0, &host, code.as_deref()));
        (c, t)
    }

    #[test]
    fn pairing_then_session() {
        let (host, client) = (identity("h1"), identity("c1"));
        let code = new_code();
        let (s, t) = serve(&host, Some(&code));
        // Case and dashes do not matter when typing the code.
        let key = pair(s, &client, &code.to_lowercase().replace('-', " ")).unwrap();
        assert!(matches!(t.join().unwrap().unwrap(), Accepted::Paired));
        assert_eq!(key, host.public);
        assert_eq!(client.host(), None);
        client.set_host("10.0.0.1:47800", &key).unwrap();
        assert_eq!(client.host(), Some(("10.0.0.1:47800".into(), key)));
        client.forget_host().unwrap();
        assert_eq!(client.host(), None);

        let (s, t) = serve(&host, None);
        let (mut tx, mut rx) = connect(s, &client, &key).unwrap();
        let Accepted::Session(mut htx, mut hrx) = t.join().unwrap().unwrap() else { panic!() };
        // Larger than one encrypted record.
        let big = Msg::Clip { last: true, bytes: (0..300_000u32).map(|v| v as u8).collect() };
        let copy = big.clone();
        // Sent from its own thread: it does not fit in the socket buffers.
        let t = std::thread::spawn(move || {
            tx.send(&copy).unwrap();
            tx.send(&Msg::Ping(5)).unwrap();
            tx
        });
        assert_eq!(hrx.recv().unwrap(), big);
        assert_eq!(hrx.recv().unwrap(), Msg::Ping(5));
        let _tx = t.join().unwrap();
        htx.send(&Msg::Pong(5)).unwrap();
        assert_eq!(rx.recv().unwrap(), Msg::Pong(5));
    }

    #[test]
    fn wrong_code_closed_pairing_and_strangers_are_refused() {
        let (host, client) = (identity("h2"), identity("c2"));
        let (s, t) = serve(&host, Some(&new_code()));
        assert!(pair(s, &client, &new_code()).is_err());
        assert!(t.join().unwrap().is_err());

        let (s, t) = serve(&host, None);
        assert!(pair(s, &client, &new_code()).is_err());
        assert!(t.join().unwrap().is_err());

        let (s, t) = serve(&host, None);
        assert_eq!(connect(s, &client, &host.public).err().unwrap().kind(), ErrorKind::PermissionDenied);
        assert!(t.join().unwrap().is_err());

        // The same when the host has new keys.
        let (s, t) = serve(&host, None);
        assert_eq!(connect(s, &client, &identity("h3").public).err().unwrap().kind(), ErrorKind::PermissionDenied);
        assert!(t.join().unwrap().is_err());
        assert!(host.trusted().is_empty() && client.trusted().is_empty());
    }

    #[test]
    fn codes_are_easy_to_read_and_forgive_lookalikes() {
        for _ in 0..200 {
            let c = new_code();
            assert_eq!(c.len(), 19);
            assert!(!c.contains(['0', '1', 'I', 'L', 'O', 'U']), "{c}");
        }
        assert_eq!(code_key("8EM1-SPD0"), code_key("8emi spdo"));
        assert_ne!(code_key("8EM1-SPD0"), code_key("8EM1-SPD2"));
    }

    #[test]
    fn only_local_addresses_are_allowed() {
        for ip in ["127.0.0.1", "192.168.1.41", "10.1.2.3", "fe80::1", "::ffff:192.168.1.1"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }
}
