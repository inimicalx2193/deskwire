//! Text and files on the Windows clipboard.

use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
};
use windows::{
    core::{w, Result},
    Win32::{
        Foundation::{HANDLE, HGLOBAL, HWND},
        System::{DataExchange::*, Memory::*, Ole::{CF_HDROP, CF_UNICODETEXT}},
        UI::Shell::{DragQueryFileW, DROPFILES, HDROP},
    },
};

const TEXT: u32 = CF_UNICODETEXT.0 as u32;

/// Changes whenever anything is copied.
#[allow(dead_code)] // the test client shares this file
pub fn version() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

struct Open;

impl Open {
    fn new() -> Result<Self> {
        // Another program may hold the clipboard for a moment.
        let mut r = Ok(());
        for _ in 0..10 {
            r = unsafe { OpenClipboard(HWND::default()) };
            if r.is_ok() {
                return Ok(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        r.map(|_| Self)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// Returns the copied text, or None when there is none or when a password
/// manager has marked it as private.
pub fn read() -> Option<String> {
    unsafe {
        let private = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        if IsClipboardFormatAvailable(TEXT).is_err() || IsClipboardFormatAvailable(private).is_ok() {
            return None;
        }
        let _open = Open::new().ok()?;
        let h = HGLOBAL(GetClipboardData(TEXT).ok()?.0);
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(p, GlobalSize(h) / 2);
        let end = all.iter().position(|&c| c == 0).unwrap_or(all.len());
        let s = String::from_utf16_lossy(&all[..end]);
        let _ = GlobalUnlock(h);
        Some(s.replace("\r\n", "\n"))
    }
}

pub fn write(text: &str) -> Result<()> {
    let wide: Vec<u16> = text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain([0]).collect();
    put(TEXT, &[], &wide)
}

/// Replaces the clipboard with `head` followed by `body`.
fn put(format: u32, head: &[u8], body: &[u16]) -> Result<()> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, head.len() + body.len() * 2)?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return Err(windows::core::Error::from_win32());
        }
        std::ptr::copy_nonoverlapping(head.as_ptr(), p, head.len());
        std::ptr::copy_nonoverlapping(body.as_ptr() as *const u8, p.add(head.len()), body.len() * 2);
        let _ = GlobalUnlock(h);
        let _open = Open::new()?;
        EmptyClipboard()?;
        // Windows owns the memory from here on.
        SetClipboardData(format, HANDLE(h.0))?;
    }
    Ok(())
}

/// Whether files were copied, and not marked as private.
#[allow(dead_code)] // the test client shares this file
pub fn has_files() -> bool {
    unsafe {
        let private = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() && IsClipboardFormatAvailable(private).is_err()
    }
}

/// Copied files and folders, or None if something else was copied.
#[allow(dead_code)]
pub fn read_files() -> Option<Vec<PathBuf>> {
    if !has_files() {
        return None;
    }
    unsafe {
        let _open = Open::new().ok()?;
        let h = HDROP(GetClipboardData(CF_HDROP.0 as u32).ok()?.0);
        let paths = (0..DragQueryFileW(h, u32::MAX, None)).map(|i| {
            let mut b = vec![0; DragQueryFileW(h, i, None) as usize + 1];
            let n = DragQueryFileW(h, i, Some(&mut b)) as usize;
            PathBuf::from(OsString::from_wide(&b[..n]))
        });
        Some(paths.collect())
    }
}

/// Puts files on the clipboard, ready to paste in Explorer.
#[allow(dead_code)]
pub fn write_files(paths: &[PathBuf]) -> Result<()> {
    let size = std::mem::size_of::<DROPFILES>();
    let head = DROPFILES { pFiles: size as u32, fWide: true.into(), ..Default::default() };
    let head = unsafe { std::slice::from_raw_parts(&head as *const _ as *const u8, size) };
    // Each path ends with a zero, and the list with one more.
    let body: Vec<u16> = paths.iter().flat_map(|p| p.as_os_str().encode_wide().chain([0])).chain([0]).collect();
    put(CF_HDROP.0 as u32, head, &body)
}
