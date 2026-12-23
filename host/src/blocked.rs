//! Tells when Windows is ignoring the client's mouse and keyboard, which it
//! does without reporting an error.

use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND},
    Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL, TOKEN_QUERY},
    System::{
        StationsAndDesktops::{CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS},
        Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

pub const NO: u8 = 0;
/// The window in front runs with more rights than this program.
pub const ADMIN_WINDOW: u8 = 1;
/// An admin prompt or the lock screen is showing.
pub const SECURE_SCREEN: u8 = 2;

/// What is blocking input at this moment.
pub fn now() -> u8 {
    // The service can use every window and desktop.
    if crate::service::active() {
        return NO;
    }
    unsafe {
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(d) => drop(CloseDesktop(d)),
            Err(_) => return SECURE_SCREEN,
        }
        if is_above_us(GetForegroundWindow()) { ADMIN_WINDOW } else { NO }
    }
}

fn is_above_us(window: HWND) -> bool {
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(window, Some(&mut id));
        if id == 0 {
            return false;
        }
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return false };
        let theirs = level(p);
        let _ = CloseHandle(p);
        matches!((theirs, level(GetCurrentProcess())), (Some(t), Some(o)) if t > o)
    }
}

/// A process's integrity level. Input only reaches windows at the same level
/// or below.
unsafe fn level(process: HANDLE) -> Option<u32> {
    let mut token = HANDLE::default();
    OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
    // Eight-byte items, as the result starts with a pointer.
    let (mut b, mut n) = ([0u64; 16], 0);
    let r = GetTokenInformation(token, TokenIntegrityLevel, Some(b.as_mut_ptr() as *mut _), std::mem::size_of_val(&b) as u32, &mut n);
    let _ = CloseHandle(token);
    r.ok()?;
    let sid = (*(b.as_ptr() as *const TOKEN_MANDATORY_LABEL)).Label.Sid;
    let last = (*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
    Some(*GetSidSubAuthority(sid, last as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::UI::WindowsAndMessaging::{FindWindowW, GetShellWindow},
    };

    #[test]
    fn ordinary_windows_are_not_above_us() {
        assert!(unsafe { level(GetCurrentProcess()) }.is_some());
        assert!(!is_above_us(HWND::default()));
        assert!(!is_above_us(unsafe { GetShellWindow() }));
    }

    /// Needs a window that runs as administrator. Give its class, such as
    /// CASCADIA_HOSTING_WINDOW_CLASS for Windows Terminal.
    #[test]
    #[ignore]
    fn administrator_windows_are_above_us() {
        let Ok(class) = std::env::var("DESKWIRE_ADMIN_CLASS") else { return println!("skipped") };
        let w = unsafe { FindWindowW(&HSTRING::from(class), PCWSTR::null()) }.expect("that window");
        assert!(is_above_us(w));
    }
}
