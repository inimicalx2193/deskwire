//! Message formats. All integers are little-endian.

use crate::segments::Run;
use std::io::{Error, ErrorKind};

pub type Result<T> = std::io::Result<T>;

pub fn bad(why: &str) -> Error {
    Error::new(ErrorKind::InvalidData, why)
}

/// Clipboard text travels in pieces so it never delays typing or the screen.
pub const CLIP_CHUNK: usize = 16 * 1024;
pub const CLIP_MAX: usize = 8 * 1024 * 1024;

/// A client that understands `Blocked` sends this as a ping.
pub const NOTICES: u32 = 0x4B43_4C42;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub id: u32,
    /// Host clock when the frame was captured, in microseconds.
    pub time_us: u64,
    /// Digest of the whole screen when the client is now exact, otherwise 0.
    pub digest: u64,
    /// Applied in this order: moves (by dy rows), video, pixels.
    pub dy: i16,
    pub moves: Vec<Run>,
    pub video: Vec<Run>,
    pub pixels: Vec<Run>,
    /// H.264 packets. All must be decoded in order, even with no video runs.
    pub packets: Vec<Vec<u8>>,
    /// LZ4 of the BGR bytes of `pixels`.
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    // Host to client
    Screen { w: u16, h: u16 },
    Frame(Frame),
    /// RGBA picture of the pointer; the client draws it locally.
    Pointer { w: u16, h: u16, hot_x: u16, hot_y: u16, rgba: Vec<u8> },
    PointerVisible(bool),
    // Client to host
    Ack(u32),
    Refresh,
    MouseMove { x: u16, y: u16 },
    MouseButton { button: u8, down: bool },
    /// 120 units per wheel notch; smaller steps are allowed.
    Wheel { dx: i16, dy: i16 },
    /// Windows set 1 scan code.
    Key { scan: u8, extended: bool, down: bool },
    Text(String),
    // Both ways
    Clip { last: bool, bytes: Vec<u8> },
    Ping(u32),
    Pong(u32),
    /// Copied files; see `files`. A copy is a start, then entries each
    /// followed by their data, then an end that says whether it is complete.
    FilesOk,
    FilesStart { bytes: u64 },
    FileEntry { path: String, dir: bool, size: u64 },
    FileData(Vec<u8>),
    FilesEnd(bool),
    FileAck(u32),
    FilesTooBig(u64),
    /// Host to client: whether Windows ignores the client's input. 0 is no, 1 an
    /// administrator window in front, 2 an admin prompt or the lock screen.
    Blocked(u8),
}

struct Out(Vec<u8>);
impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend(v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend(v);
    }
    fn runs(&mut self, v: &[Run]) {
        self.u32(v.len() as u32);
        for r in v {
            self.u8(r.col);
            self.u16(r.y);
            self.u16(r.len);
        }
    }
}

struct In<'a>(&'a [u8]);
impl In<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(|| bad("message too short"))?;
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn flag(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn runs(&mut self) -> Result<Vec<Run>> {
        let n = self.u32()? as usize;
        // Growing as data is read keeps a false count from reserving memory.
        let mut v = Vec::new();
        for _ in 0..n {
            v.push(Run { col: self.u8()?, y: self.u16()?, len: self.u16()? });
        }
        Ok(v)
    }
}

impl Msg {
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Out(Vec::new());
        match self {
            Msg::Screen { w, h } => {
                o.u8(1);
                o.u16(*w);
                o.u16(*h);
            }
            Msg::Frame(f) => {
                o.u8(2);
                o.u32(f.id);
                o.u64(f.time_us);
                o.u64(f.digest);
                o.u16(f.dy as u16);
                o.runs(&f.moves);
                o.runs(&f.video);
                o.runs(&f.pixels);
                o.u32(f.packets.len() as u32);
                f.packets.iter().for_each(|p| o.bytes(p));
                o.bytes(&f.data);
            }
            Msg::Pointer { w, h, hot_x, hot_y, rgba } => {
                o.u8(3);
                [w, h, hot_x, hot_y].into_iter().for_each(|v| o.u16(*v));
                o.bytes(rgba);
            }
            Msg::PointerVisible(v) => {
                o.u8(4);
                o.u8(*v as u8);
            }
            Msg::Ack(id) => {
                o.u8(16);
                o.u32(*id);
            }
            Msg::Refresh => o.u8(17),
            Msg::MouseMove { x, y } => {
                o.u8(18);
                o.u16(*x);
                o.u16(*y);
            }
            Msg::MouseButton { button, down } => {
                o.u8(19);
                o.u8(*button);
                o.u8(*down as u8);
            }
            Msg::Wheel { dx, dy } => {
                o.u8(20);
                o.u16(*dx as u16);
                o.u16(*dy as u16);
            }
            Msg::Key { scan, extended, down } => {
                o.u8(21);
                o.u8(*scan);
                o.u8(*extended as u8);
                o.u8(*down as u8);
            }
            Msg::Text(s) => {
                o.u8(22);
                o.bytes(s.as_bytes());
            }
            Msg::Clip { last, bytes } => {
                o.u8(32);
                o.u8(*last as u8);
                o.bytes(bytes);
            }
            Msg::Ping(v) => {
                o.u8(33);
                o.u32(*v);
            }
            Msg::Pong(v) => {
                o.u8(34);
                o.u32(*v);
            }
            Msg::FilesOk => o.u8(35),
            Msg::FilesStart { bytes } => {
                o.u8(36);
                o.u64(*bytes);
            }
            Msg::FileEntry { path, dir, size } => {
                o.u8(37);
                o.bytes(path.as_bytes());
                o.u8(*dir as u8);
                o.u64(*size);
            }
            Msg::FileData(b) => {
                o.u8(38);
                o.bytes(b);
            }
            Msg::FilesEnd(ok) => {
                o.u8(39);
                o.u8(*ok as u8);
            }
            Msg::FileAck(n) => {
                o.u8(40);
                o.u32(*n);
            }
            Msg::FilesTooBig(n) => {
                o.u8(41);
                o.u64(*n);
            }
            Msg::Blocked(v) => {
                o.u8(42);
                o.u8(*v);
            }
        }
        o.0
    }

    pub fn decode(b: &[u8]) -> Result<Msg> {
        let mut i = In(b);
        let m = match i.u8()? {
            1 => Msg::Screen { w: i.u16()?, h: i.u16()? },
            2 => {
                let mut f = Frame {
                    id: i.u32()?,
                    time_us: i.u64()?,
                    digest: i.u64()?,
                    dy: i.u16()? as i16,
                    moves: i.runs()?,
                    video: i.runs()?,
                    pixels: i.runs()?,
                    ..Default::default()
                };
                for _ in 0..i.u32()? {
                    f.packets.push(i.bytes()?);
                }
                f.data = i.bytes()?;
                Msg::Frame(f)
            }
            3 => {
                let (w, h, hot_x, hot_y, rgba) = (i.u16()?, i.u16()?, i.u16()?, i.u16()?, i.bytes()?);
                if rgba.len() != w as usize * h as usize * 4 {
                    return Err(bad("pointer picture has the wrong size"));
                }
                Msg::Pointer { w, h, hot_x, hot_y, rgba }
            }
            4 => Msg::PointerVisible(i.flag()?),
            16 => Msg::Ack(i.u32()?),
            17 => Msg::Refresh,
            18 => Msg::MouseMove { x: i.u16()?, y: i.u16()? },
            19 => Msg::MouseButton { button: i.u8()?, down: i.flag()? },
            20 => Msg::Wheel { dx: i.u16()? as i16, dy: i.u16()? as i16 },
            21 => Msg::Key { scan: i.u8()?, extended: i.flag()?, down: i.flag()? },
            22 => Msg::Text(String::from_utf8(i.bytes()?).map_err(|_| bad("text is not UTF-8"))?),
            32 => Msg::Clip { last: i.flag()?, bytes: i.bytes()? },
            33 => Msg::Ping(i.u32()?),
            34 => Msg::Pong(i.u32()?),
            35 => Msg::FilesOk,
            36 => Msg::FilesStart { bytes: i.u64()? },
            37 => Msg::FileEntry {
                path: String::from_utf8(i.bytes()?).map_err(|_| bad("a file name is not UTF-8"))?,
                dir: i.flag()?,
                size: i.u64()?,
            },
            38 => Msg::FileData(i.bytes()?),
            39 => Msg::FilesEnd(i.flag()?),
            40 => Msg::FileAck(i.u32()?),
            41 => Msg::FilesTooBig(i.u64()?),
            42 => Msg::Blocked(i.u8()?),
            _ => return Err(bad("unknown message")),
        };
        if i.0.is_empty() { Ok(m) } else { Err(bad("extra bytes after message")) }
    }
}

/// Splits clipboard text into messages.
pub fn clip_messages(text: &str) -> Vec<Msg> {
    if text.is_empty() || text.len() > CLIP_MAX {
        return Vec::new();
    }
    let n = text.len().div_ceil(CLIP_CHUNK);
    text.as_bytes()
        .chunks(CLIP_CHUNK)
        .enumerate()
        .map(|(i, c)| Msg::Clip { last: i + 1 == n, bytes: c.to_vec() })
        .collect()
}

/// Joins clipboard pieces back together.
#[derive(Default)]
pub struct ClipJoin(Vec<u8>);

impl ClipJoin {
    pub fn push(&mut self, last: bool, bytes: &[u8]) -> Result<Option<String>> {
        if self.0.len() + bytes.len() > CLIP_MAX {
            return Err(bad("clipboard text too long"));
        }
        self.0.extend(bytes);
        if !last {
            return Ok(None);
        }
        String::from_utf8(std::mem::take(&mut self.0)).map(Some).map_err(|_| bad("clipboard is not UTF-8"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<Msg> {
        let run = Run { col: 3, y: 500, len: 9 };
        vec![
            Msg::Screen { w: 1920, h: 1080 },
            Msg::Frame(Frame {
                id: 7,
                time_us: 1 << 40,
                digest: u64::MAX,
                dy: -120,
                moves: vec![run],
                video: vec![run, run],
                pixels: vec![],
                packets: vec![vec![1, 2, 3], vec![]],
                data: vec![9; 40],
            }),
            Msg::Pointer { w: 2, h: 1, hot_x: 1, hot_y: 0, rgba: vec![5; 8] },
            Msg::PointerVisible(true),
            Msg::Ack(9),
            Msg::Refresh,
            Msg::MouseMove { x: 1, y: 2 },
            Msg::MouseButton { button: 2, down: true },
            Msg::Wheel { dx: -5, dy: 120 },
            Msg::Key { scan: 0x1C, extended: true, down: false },
            Msg::Text("héllo".into()),
            Msg::Clip { last: true, bytes: vec![65] },
            Msg::Ping(1),
            Msg::Pong(2),
            Msg::FilesOk,
            Msg::FilesStart { bytes: 1 << 33 },
            Msg::FileEntry { path: "a/é.txt".into(), dir: false, size: 5 },
            Msg::FileData(vec![7; 5]),
            Msg::FilesEnd(true),
            Msg::FileAck(5),
            Msg::FilesTooBig(1 << 40),
            Msg::Blocked(2),
        ]
    }

    #[test]
    fn every_message_survives_a_round_trip() {
        for m in samples() {
            assert_eq!(Msg::decode(&m.encode()).unwrap(), m);
        }
    }

    #[test]
    fn damaged_messages_never_panic() {
        for m in samples() {
            let b = m.encode();
            for i in 0..b.len() {
                let _ = Msg::decode(&b[..i]);
                for v in [0, 1, 0x7F, 0xFF] {
                    let mut d = b.clone();
                    d[i] = v;
                    let _ = Msg::decode(&d);
                }
            }
        }
    }

    #[test]
    fn clipboard_text_is_split_and_joined() {
        let text = "añ字\n".repeat(20_000);
        let mut j = ClipJoin::default();
        let mut got = None;
        for m in clip_messages(&text) {
            if let Msg::Clip { last, bytes } = m {
                got = j.push(last, &bytes).unwrap();
            }
        }
        assert_eq!(got.unwrap(), text);
    }
}
