//! Follows Windows between its desktops. Admin prompts and the lock screen
//! have their own, and a thread only sees and controls the one it is on.

use crate::service;
use std::cell::RefCell;
use windows::{
    core::Result,
    Win32::{
        Foundation::HANDLE,
        System::StationsAndDesktops::{
            CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
        },
    },
};

const GENERIC_ALL: u32 = 0x1000_0000;

thread_local! {
    static ON: RefCell<Option<(HDESK, Vec<u16>)>> = const { RefCell::new(None) };
}

/// Moves this thread to the desktop on screen. The thread must not own any
/// windows. Does nothing without the service, as only it has the rights.
pub fn follow() -> Result<()> {
    if service::active() { unsafe { switch() } } else { Ok(()) }
}

unsafe fn switch() -> Result<()> {
    let new = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL))?;
    let mut name = vec![0u16; 128];
    let named = GetUserObjectInformationW(HANDLE(new.0), UOI_NAME, Some(name.as_mut_ptr() as *mut _), 256, None);
    ON.with_borrow_mut(|on| {
        let same = on.as_ref().is_some_and(|o| o.1 == name);
        if let Err(e) = named.and_then(|_| if same { Ok(()) } else { SetThreadDesktop(new) }) {
            let _ = CloseDesktop(new);
            return Err(e);
        }
        let unused = if same { Some(new) } else { on.replace((new, name)).map(|o| o.0) };
        if let Some(d) = unused {
            let _ = CloseDesktop(d);
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_desktop_on_screen() {
        // Build machines may have no desktop on screen.
        if unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL)) }.map(|d| unsafe { CloseDesktop(d) }).is_err() {
            return println!("skipped");
        }
        std::thread::spawn(|| {
            for _ in 0..3 {
                unsafe { switch() }.unwrap();
            }
            ON.with_borrow(|on| assert!(on.is_some()));
        })
        .join()
        .unwrap();
    }
}
