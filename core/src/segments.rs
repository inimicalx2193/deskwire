//! The screen is handled as segments: SEG pixels wide, one row high.
//! They are indexed as col * rows + row, so each column strip is contiguous.

pub const SEG: usize = 64;

/// Vertical run of segments in one column strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub col: u8,
    pub y: u16,
    pub len: u16,
}

impl Run {
    pub fn rows(self) -> std::ops::Range<usize> {
        self.y as usize..self.y as usize + self.len as usize
    }
}

/// Builds runs from (col, row) pairs sorted by column, then row.
pub fn to_runs(segs: impl IntoIterator<Item = (usize, usize)>) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    for (c, y) in segs {
        match out.last_mut() {
            Some(r) if r.col as usize == c && r.rows().end == y => r.len += 1,
            _ => out.push(Run { col: c as u8, y: y as u16, len: 1 }),
        }
    }
    out
}

/// Byte range of a segment in a tightly packed BGRA frame.
pub fn seg_bytes(w: usize, col: usize, y: usize) -> std::ops::Range<usize> {
    let x0 = col * SEG;
    let x1 = (x0 + SEG).min(w);
    (y * w + x0) * 4..(y * w + x1) * 4
}

pub struct Hashes {
    pub h: Vec<u64>,
    /// True when every pixel in the segment is the same colour.
    pub flat: Vec<bool>,
}

fn hash_segment(px: &[u8]) -> (u64, bool) {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    // Alpha carries no information on a desktop, so it is ignored.
    const OPAQUE: u32 = 0xFF00_0000;
    const OPAQUE2: u64 = (OPAQUE as u64) << 32 | OPAQUE as u64;
    let first = u32::from_le_bytes(px[..4].try_into().unwrap()) | OPAQUE;
    let pair = (first as u64) << 32 | first as u64;
    let mut h = px.len() as u64;
    let mut diff = 0u64;
    let mut chunks = px.chunks_exact(8);
    for c in &mut chunks {
        let v = u64::from_le_bytes(c.try_into().unwrap()) | OPAQUE2;
        diff |= v ^ pair;
        h = (h ^ v).wrapping_mul(K);
        h ^= h >> 29;
    }
    if let Ok(r) = <[u8; 4]>::try_from(chunks.remainder()) {
        let v = u32::from_le_bytes(r) | OPAQUE;
        diff |= (v ^ first) as u64;
        h = (h ^ v as u64).wrapping_mul(K);
        h ^= h >> 29;
    }
    // Zero is reserved for "unknown".
    (h.max(1), diff == 0)
}

pub fn hash_frame(px: &[u8], w: usize, rows: usize) -> Hashes {
    let cols = w.div_ceil(SEG);
    let mut h = vec![0; cols * rows];
    let mut flat = vec![false; cols * rows];
    for (y, row) in px.chunks_exact(w * 4).take(rows).enumerate() {
        for (c, seg) in row.chunks(SEG * 4).enumerate() {
            (h[c * rows + y], flat[c * rows + y]) = hash_segment(seg);
        }
    }
    Hashes { h, flat }
}

/// One number for the whole screen, so both ends can check they agree.
pub fn digest(h: &[u64]) -> u64 {
    h.iter().fold(1u64, |d, v| (d ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(31)).max(1)
}
