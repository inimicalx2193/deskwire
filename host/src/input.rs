//! Replays the client's mouse and keyboard on this computer.

use crate::{blocked, desktop};
use deskwire_core::wire::Msg;
use std::collections::HashSet;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Remembers what is held down, so nothing stays stuck after a disconnect.
#[derive(Default)]
pub struct Input {
    keys: HashSet<(u8, bool)>,
    buttons: HashSet<u8>,
    /// Released while Windows was ignoring input, so still down for Windows.
    lost_keys: HashSet<(u8, bool)>,
    lost_buttons: HashSet<u8>,
}

fn send(events: &[INPUT]) {
    // Windows drops input aimed at the lock screen or administrator windows.
    unsafe { SendInput(events, size_of::<INPUT>() as i32) };
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    let mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, ..Default::default() };
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } }
}

fn key(scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    let ki = KEYBDINPUT { wScan: scan, dwFlags: flags, ..Default::default() };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }
}

/// Releases Ctrl, Shift, Alt and Windows keys that are down. If an earlier
/// host was killed while a client held one, it would otherwise stay down.
pub fn release_modifiers() -> bool {
    let keys = [
        (VK_LCONTROL, 0x1D, false),
        (VK_RCONTROL, 0x1D, true),
        (VK_LSHIFT, 0x2A, false),
        (VK_RSHIFT, 0x36, false),
        (VK_LMENU, 0x38, false),
        (VK_RMENU, 0x38, true),
        (VK_LWIN, 0x5B, true),
        (VK_RWIN, 0x5C, true),
    ];
    let mut any = false;
    let _ = desktop::follow();
    for (vk, scan, extended) in keys {
        if unsafe { GetAsyncKeyState(vk.0 as i32) } < 0 {
            let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            send(&[key(scan, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP | ext)]);
            any = true;
        }
    }
    any
}

impl Input {
    /// Repeats releases that Windows ignored, once it listens again. Call it
    /// often: the client sends something at least every second.
    pub fn recover(&mut self) {
        if self.lost_keys.is_empty() && self.lost_buttons.is_empty() || blocked::now() != blocked::NO {
            return;
        }
        for (scan, extended) in std::mem::take(&mut self.lost_keys) {
            self.key(scan, extended, false);
        }
        for b in std::mem::take(&mut self.lost_buttons) {
            self.button(b, false);
        }
    }

    /// `w` and `h` are the screen size that mouse positions refer to.
    pub fn handle(&mut self, m: &Msg, w: usize, h: usize) {
        // On failure, the input goes where the last one went.
        let _ = desktop::follow();
        match *m {
            Msg::MouseMove { x, y } => {
                // Windows wants 0..65535 across the screen; aim mid-pixel.
                let scale = |v: u16, n: usize| ((v as usize * 65536 + 32768) / n.max(1)).min(65535) as i32;
                send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, scale(x, w), scale(y, h), 0)]);
            }
            Msg::MouseButton { button, down } => self.button(button, down),
            Msg::Wheel { dx, dy } => {
                if dy != 0 {
                    send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, dy as i32)]);
                }
                if dx != 0 {
                    send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx as i32)]);
                }
            }
            Msg::Key { scan, extended, down } => self.key(scan, extended, down),
            Msg::Text(ref s) => {
                let ev: Vec<INPUT> = s
                    .encode_utf16()
                    .flat_map(|u| [key(u, KEYEVENTF_UNICODE), key(u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)])
                    .collect();
                send(&ev);
            }
            _ => {}
        }
    }

    fn button(&mut self, button: u8, down: bool) {
        let (flags, data) = match (button, down) {
            (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, false) => (MOUSEEVENTF_LEFTUP, 0),
            (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (3 | 4, true) => (MOUSEEVENTF_XDOWN, button as i32 - 2),
            (3 | 4, false) => (MOUSEEVENTF_XUP, button as i32 - 2),
            _ => return,
        };
        if down {
            self.buttons.insert(button);
            self.lost_buttons.remove(&button);
        } else {
            self.buttons.remove(&button);
            if blocked::now() != blocked::NO {
                self.lost_buttons.insert(button);
            }
        }
        send(&[mouse(flags, 0, 0, data)]);
    }

    fn key(&mut self, scan: u8, extended: bool, down: bool) {
        let mut f = KEYEVENTF_SCANCODE;
        if extended {
            f |= KEYEVENTF_EXTENDEDKEY;
        }
        if down {
            self.keys.insert((scan, extended));
            self.lost_keys.remove(&(scan, extended));
        } else {
            self.keys.remove(&(scan, extended));
            if blocked::now() != blocked::NO {
                self.lost_keys.insert((scan, extended));
            }
            f |= KEYEVENTF_KEYUP;
        }
        send(&[key(scan as u16, f)]);
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let _ = desktop::follow();
        for (scan, extended) in self.keys.clone() {
            self.key(scan, extended, false);
        }
        for b in self.buttons.clone() {
            self.button(b, false);
        }
    }
}
