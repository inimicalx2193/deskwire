//! Repackages H.264 for Apple's decoder, which wants length-prefixed units
//! and the parameter sets kept apart, instead of start codes.

pub const SPS: u8 = 7;
pub const PPS: u8 = 8;

/// Splits a start-code (Annex B) stream into its units.
pub fn units(b: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let ends = starts.iter().skip(1).copied().chain([b.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&s, e)| {
            // Zeros before the next start code are padding: a unit never
            // ends in a zero byte.
            let u = &b[s + 3..e];
            let n = u.iter().rposition(|&v| v != 0).map_or(0, |p| p + 1);
            &u[..n]
        })
        .filter(|u| !u.is_empty())
        .collect()
}

pub fn kind(unit: &[u8]) -> u8 {
    unit[0] & 31
}

#[derive(Default, Debug, PartialEq)]
pub struct Picture {
    pub sps: Option<Vec<u8>>,
    pub pps: Option<Vec<u8>>,
    /// Picture units, each with a 4-byte big-endian length in front.
    pub data: Vec<u8>,
}

pub fn repackage(packet: &[u8]) -> Picture {
    let mut p = Picture::default();
    for u in units(packet) {
        match kind(u) {
            SPS => p.sps = Some(u.to_vec()),
            PPS => p.pps = Some(u.to_vec()),
            // Access unit delimiters and padding carry nothing.
            9 | 12 => {}
            _ => {
                p.data.extend((u.len() as u32).to_be_bytes());
                p.data.extend(u);
            }
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_is_split_and_repackaged() {
        let b = [
            0, 0, 0, 1, 9, 0xF0, // delimiter
            0, 0, 0, 1, 0x67, 1, 2, 3, // SPS
            0, 0, 1, 0x68, 4, // PPS
            0, 0, 0, 1, 0x65, 0, 0, 3, 1, 9, 0, 0, // picture, then padding
        ];
        let p = repackage(&b);
        assert_eq!(p.sps.unwrap(), [0x67, 1, 2, 3]);
        assert_eq!(p.pps.unwrap(), [0x68, 4]);
        assert_eq!(p.data, [0, 0, 0, 6, 0x65, 0, 0, 3, 1, 9]);
    }

    #[test]
    fn odd_input_is_harmless() {
        for b in [&[][..], &[0, 0], &[0, 0, 1], &[1, 2, 3, 4], &[0, 0, 1, 0, 0, 1]] {
            assert_eq!(repackage(b), Picture::default());
        }
    }
}
