//! Messages for the terminal, the app's log view and the log file.
//! Never log pairing codes: the file outlives them.

use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::Mutex,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

const KEEP: usize = 1000;
const MAX_FILE: u64 = 1 << 20;

struct Book {
    lines: VecDeque<String>,
    /// How many lines were ever added.
    total: usize,
    file: Option<File>,
}

static BOOK: Mutex<Book> = Mutex::new(Book { lines: VecDeque::new(), total: 0, file: None });

#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::logbook::add(format!($($a)*)) };
}

/// The local time as HH:MM:SS.
pub fn clock() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond)
}

pub fn add(text: String) {
    println!("{text}");
    let t = unsafe { GetLocalTime() };
    let mut b = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = &mut b.file {
        let _ = writeln!(f, "{:04}-{:02}-{:02} {} {text}", t.wYear, t.wMonth, t.wDay, clock());
    }
    b.lines.push_back(format!("{}  {text}", clock()));
    b.total += 1;
    if b.lines.len() > KEEP {
        b.lines.pop_front();
    }
}

/// Also writes to `path` from now on, starting over once it is large.
pub fn save_to(path: &Path) {
    let large = path.metadata().is_ok_and(|m| m.len() > MAX_FILE);
    let file = OpenOptions::new().create(true).write(true).append(!large).truncate(large).open(path);
    BOOK.lock().unwrap_or_else(|e| e.into_inner()).file = file.ok();
}

/// Lines added after the first `seen`, and the new total.
pub fn since(seen: usize) -> (Vec<String>, usize) {
    let b = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let new = (b.total - seen.min(b.total)).min(b.lines.len());
    (b.lines.iter().skip(b.lines.len() - new).cloned().collect(), b.total)
}
