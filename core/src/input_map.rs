//! Turns Mac input into what the Windows host expects.

/// Windows scan code and its "extended" flag for a Mac key code.
///
/// Left Command and both Control keys act as Ctrl, so Cmd+C copies as it does
/// on a Mac. Right Command is the Windows key, and Option is Alt.
pub fn scan_code(mac: u16) -> Option<(u8, bool)> {
    let plain = |s| Some((s, false));
    let ext = |s| Some((s, true));
    match mac {
        // Letters
        0 => plain(0x1E),
        1 => plain(0x1F),
        2 => plain(0x20),
        3 => plain(0x21),
        4 => plain(0x23),
        5 => plain(0x22),
        6 => plain(0x2C),
        7 => plain(0x2D),
        8 => plain(0x2E),
        9 => plain(0x2F),
        11 => plain(0x30),
        12 => plain(0x10),
        13 => plain(0x11),
        14 => plain(0x12),
        15 => plain(0x13),
        16 => plain(0x15),
        17 => plain(0x14),
        31 => plain(0x18),
        32 => plain(0x16),
        34 => plain(0x17),
        35 => plain(0x19),
        37 => plain(0x26),
        38 => plain(0x24),
        40 => plain(0x25),
        45 => plain(0x31),
        46 => plain(0x32),
        // Digits
        18 => plain(0x02),
        19 => plain(0x03),
        20 => plain(0x04),
        21 => plain(0x05),
        23 => plain(0x06),
        22 => plain(0x07),
        26 => plain(0x08),
        28 => plain(0x09),
        25 => plain(0x0A),
        29 => plain(0x0B),
        // Punctuation
        27 => plain(0x0C), // -
        24 => plain(0x0D), // =
        33 => plain(0x1A), // [
        30 => plain(0x1B), // ]
        41 => plain(0x27), // ;
        39 => plain(0x28), // '
        50 => plain(0x29), // `
        42 => plain(0x2B), // backslash
        43 => plain(0x33), // ,
        47 => plain(0x34), // .
        44 => plain(0x35), // /
        10 => plain(0x56), // the extra key on ISO keyboards
        // Editing and movement
        36 => plain(0x1C),
        48 => plain(0x0F),
        49 => plain(0x39),
        51 => plain(0x0E),
        53 => plain(0x01),
        114 => ext(0x52), // Help sits where Insert does
        115 => ext(0x47),
        116 => ext(0x49),
        117 => ext(0x53),
        119 => ext(0x4F),
        121 => ext(0x51),
        123 => ext(0x4B),
        124 => ext(0x4D),
        125 => ext(0x50),
        126 => ext(0x48),
        // Modifiers
        56 => plain(0x2A),
        60 => plain(0x36),
        57 => plain(0x3A),
        59 => plain(0x1D),
        62 => ext(0x1D),
        55 => plain(0x1D),
        54 => ext(0x5C),
        58 => plain(0x38),
        61 => ext(0x38),
        // Function keys
        122 => plain(0x3B),
        120 => plain(0x3C),
        99 => plain(0x3D),
        118 => plain(0x3E),
        96 => plain(0x3F),
        97 => plain(0x40),
        98 => plain(0x41),
        100 => plain(0x42),
        101 => plain(0x43),
        109 => plain(0x44),
        103 => plain(0x57),
        111 => plain(0x58),
        // Number pad
        82 => plain(0x52),
        83 => plain(0x4F),
        84 => plain(0x50),
        85 => plain(0x51),
        86 => plain(0x4B),
        87 => plain(0x4C),
        88 => plain(0x4D),
        89 => plain(0x47),
        91 => plain(0x48),
        92 => plain(0x49),
        65 => plain(0x53),
        67 => plain(0x37),
        69 => plain(0x4E),
        78 => plain(0x4A),
        75 => ext(0x35),
        76 => ext(0x1C),
        71 => plain(0x45),
        _ => None,
    }
}

pub const CAPS_LOCK: u16 = 57;

/// The modifier flag bit that tells whether this exact key is held.
pub fn modifier_bit(mac: u16) -> Option<usize> {
    Some(match mac {
        59 => 0x0001, // left Control
        56 => 0x0002, // left Shift
        60 => 0x0004, // right Shift
        55 => 0x0008, // left Command
        54 => 0x0010, // right Command
        58 => 0x0020, // left Option
        61 => 0x0040, // right Option
        62 => 0x2000, // right Control
        _ => return None,
    })
}

/// Tracks held Mac keys. Two Mac keys can share one Windows key, so the
/// Windows key is released only when the last of them is.
#[derive(Default)]
pub struct Held(Vec<u16>);

impl Held {
    fn count(&self, code: (u8, bool)) -> usize {
        self.0.iter().filter(|&&k| scan_code(k) == Some(code)).count()
    }

    /// Returns the (scan, extended, down) event to send, if any.
    pub fn change(&mut self, mac: u16, down: bool) -> Option<(u8, bool, bool)> {
        let code = scan_code(mac)?;
        let known = self.0.contains(&mac);
        if down {
            let shared = self.count(code) > known as usize;
            if !known {
                self.0.push(mac);
            }
            // A known key going down again is auto-repeat, which is passed on.
            (!shared).then_some((code.0, code.1, true))
        } else {
            self.0.retain(|&k| k != mac);
            (known && self.count(code) == 0).then_some((code.0, code.1, false))
        }
    }

    /// Releases everything, for when the window loses the keyboard.
    pub fn release_all(&mut self) -> Vec<(u8, bool, bool)> {
        self.0.clone().into_iter().filter_map(|k| self.change(k, false)).collect()
    }
}

/// Converts a point in the view (origin top left) to a host pixel, where the
/// picture is centred and scaled to fit. Points outside land on the edge.
pub fn to_host(p: (f64, f64), view: (f64, f64), host: (u16, u16)) -> (u16, u16) {
    let (hw, hh) = (host.0.max(1) as f64, host.1.max(1) as f64);
    let scale = (view.0 / hw).min(view.1 / hh).max(1e-6);
    let one = |p: f64, v: f64, h: f64| ((p - (v - h * scale) / 2.0) / scale).floor().clamp(0.0, h - 1.0) as u16;
    (one(p.0, view.0, hw), one(p.1, view.1, hh))
}

/// Collects fractional scrolling into whole wheel units (120 per notch).
#[derive(Default)]
pub struct Wheel {
    x: f64,
    y: f64,
}

impl Wheel {
    /// Trackpads report points; a wheel reports lines.
    pub fn add(&mut self, dx: f64, dy: f64, precise: bool) -> Option<(i16, i16)> {
        // A Windows notch scrolls about 100 pixels in a browser.
        let k = if precise { 1.2 } else { 120.0 };
        // Positive means left on a Mac but right on Windows.
        self.x -= dx * k;
        self.y += dy * k;
        let whole = |v: &mut f64| {
            let n = v.trunc().clamp(-32000.0, 32000.0);
            *v -= n;
            n as i16
        };
        let r = (whole(&mut self.x), whole(&mut self.y));
        (r != (0, 0)).then_some(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_keys_share_a_scan_code_by_accident() {
        let mut seen = std::collections::HashMap::new();
        for k in 0..128u16 {
            if let Some(c) = scan_code(k) {
                if let Some(old) = seen.insert(c, k) {
                    // Left Command deliberately doubles as left Control.
                    assert_eq!((old, k), (55, 59), "{c:?}");
                }
            }
        }
        assert_eq!(seen.len(), 100);
    }

    #[test]
    fn shared_and_repeated_keys_are_released_once() {
        let mut h = Held::default();
        assert_eq!(h.change(55, true), Some((0x1D, false, true)));
        assert_eq!(h.change(59, true), None);
        assert_eq!(h.change(55, false), None);
        assert_eq!(h.change(59, false), Some((0x1D, false, false)));
        assert_eq!(h.change(59, false), None);
        assert_eq!(h.change(0, true), Some((0x1E, false, true)));
        assert_eq!(h.change(0, true), Some((0x1E, false, true)));
        assert_eq!(h.release_all(), [(0x1E, false, false)]);
        assert!(h.release_all().is_empty());
    }

    #[test]
    fn pointer_maps_through_letterboxing() {
        let host = (1920, 1080);
        assert_eq!(to_host((0.0, 0.0), (960.0, 540.0), host), (0, 0));
        assert_eq!(to_host((480.0, 270.0), (960.0, 540.0), host), (960, 540));
        // Black bars of 50 above and below.
        assert_eq!(to_host((480.0, 50.0), (960.0, 640.0), host), (960, 0));
        assert_eq!(to_host((480.0, 10.0), (960.0, 640.0), host), (960, 0));
        assert_eq!(to_host((5000.0, 5000.0), (960.0, 640.0), host), (1919, 1079));
    }

    #[test]
    fn small_scrolls_add_up() {
        let mut w = Wheel::default();
        let total: i32 = (0..100).filter_map(|_| w.add(0.0, 0.25, true)).map(|v| v.1 as i32).sum();
        assert!((29..=30).contains(&total));
        assert_eq!(Wheel::default().add(1.0, -1.0, false), Some((-120, -120)));
    }
}
