//! Lets the service touch files and the clipboard with only the signed-in
//! user's rights.

use crate::clip::Helper;
use std::{
    ffi::OsString,
    fs::File,
    os::windows::{ffi::OsStringExt, io::FromRawHandle},
    path::PathBuf,
};
use windows::{
    core::{Error, Result, HSTRING, PWSTR},
    Win32::{
        Foundation::{CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0},
        Security::{ImpersonateLoggedOnUser, RevertToSelf, SECURITY_ATTRIBUTES},
        System::{
            Pipes::CreatePipe,
            RemoteDesktop::{ProcessIdToSessionId, WTSQueryUserToken},
            Threading::*,
        },
        UI::Shell::GetUserProfileDirectoryW,
    },
};

fn step<T>(name: &str, r: Result<T>) -> Result<T> {
    r.map_err(|e| Error::new(e.code(), format!("{name}: {}", e.message())))
}

/// Closes a handle when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Fails when nobody is signed in on this session.
fn token() -> Result<Owned> {
    let (mut session, mut token) = (0, HANDLE::default());
    unsafe {
        step("session", ProcessIdToSessionId(GetCurrentProcessId(), &mut session))?;
        step("token", WTSQueryUserToken(session, &mut token))?;
    }
    Ok(Owned(token))
}

/// While this exists, the current thread has the user's rights.
pub struct AsUser {
    pub profile: PathBuf,
}

/// Fails when nobody is signed in on this session.
pub fn become_user() -> Result<AsUser> {
    let token = token()?;
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    unsafe {
        step("profile", GetUserProfileDirectoryW(token.0, PWSTR(b.as_mut_ptr()), &mut n))?;
        step("rights", ImpersonateLoggedOnUser(token.0))?;
    }
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    Ok(AsUser { profile: OsString::from_wide(&b[..end]).into() })
}

impl Drop for AsUser {
    fn drop(&mut self) {
        if unsafe { RevertToSelf() }.is_err() {
            // Never carry on with uncertain rights.
            std::process::abort();
        }
    }
}

/// Two ends of a pipe: ours, which stays here, and the helper's.
unsafe fn pipe(ours_reads: bool) -> Result<(File, Owned)> {
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, bInheritHandle: true.into(), ..Default::default() };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    step("pipe", CreatePipe(&mut r, &mut w, Some(&sa), 0))?;
    let (ours, theirs) = if ours_reads { (r, w) } else { (w, r) };
    let (file, theirs) = (File::from_raw_handle(ours.0), Owned(theirs));
    step("pipe", keep(ours))?;
    Ok((file, theirs))
}

/// Starts the clipboard helper with the user's rights.
pub fn start_helper() -> Result<Helper> {
    let token = token()?;
    let exe = std::env::current_exe().map_err(|_| Error::from_win32())?;
    let mut command: Vec<u16> = format!("\"{}\" --clipboard\0", exe.display()).encode_utf16().collect();
    let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
    let folder = exe.parent().map(HSTRING::from).unwrap_or_default();
    unsafe {
        let ((input, their_in), (output, their_out)) = (pipe(false)?, pipe(true)?);
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: their_in.0,
            hStdOutput: their_out.0,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        step("start", CreateProcessAsUserW(token.0, None, PWSTR(command.as_mut_ptr()), None, None, true, CREATE_NO_WINDOW, None, &folder, &si, &mut pi))?;
        let _ = CloseHandle(pi.hThread);
        let p = pi.hProcess.0 as usize;
        let end = Box::new(move || {
            let p = Owned(HANDLE(p as *mut _));
            if WaitForSingleObject(p.0, 500) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(p.0, 1);
            }
        });
        Ok(Helper { input, output, end })
    }
}
/// Stops programs that this one starts from getting a handle.
pub fn keep(h: HANDLE) -> Result<()> {
    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
}
