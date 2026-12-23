//! The Windows app: pairing codes, connected devices and the log, in a window
//! that hides to an icon near the clock.
//!
//! Usage: deskwire-app [--hidden] [--bind ADDR:PORT]
//!        deskwire-app --quit    (ends the running one; used by the installer)

#![windows_subsystem = "windows"]

use deskwire_core::PORT;
use deskwire_host::{
    log, logbook,
    server::{home, Device, Server},
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    net::{IpAddr, UdpSocket},
    sync::Arc,
};
use windows::{
    core::{w, Result, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{CreateFontW, COLOR_BTNFACE, HBRUSH, HFONT},
        System::{
            ApplicationInstallationAndServicing::{ActivateActCtx, CreateActCtxW, ACTCTXW},
            LibraryLoader::GetModuleHandleW,
            Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ},
            SystemInformation::GetSystemDirectoryW,
        },
        UI::{
            Controls::*,
            HiDpi::{GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE},
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: PCWSTR = w!("DeskwireHost");
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: PCWSTR = w!("Deskwire");

/// Sent by the icon near the clock.
const WM_TRAY: u32 = WM_APP + 1;
/// Sent by a second copy of the app, so the first one shows itself.
const WM_SHOW: u32 = WM_APP + 2;

const STATUS: i32 = 101;
const PAIR: i32 = 102;
const CODE: i32 = 103;
const HINT: i32 = 104;
const DEVICES: i32 = 106;
const AUTOSTART: i32 = 107;
const SHOW_LOG: i32 = 108;
const QUIT: i32 = 109;
const LOG: i32 = 110;
const OPEN: i32 = 111;

const WIDTH: i32 = 560;
const HEIGHT: i32 = 372;
const HEIGHT_WITH_LOG: i32 = 632;

struct Ui {
    server: Arc<Server>,
    window: HWND,
    icon: HICON,
    dpi: i32,
    log_shown: Cell<bool>,
    log_seen: Cell<usize>,
    pairing_shown: Cell<bool>,
    told_hidden: Cell<bool>,
    devices: RefCell<Option<Vec<Device>>>,
    /// Broadcast when Explorer restarts and its icons need adding again.
    taskbar_created: u32,
}

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

fn with_ui<R>(f: impl FnOnce(&Ui) -> R) -> Option<R> {
    UI.with(|u| u.get().map(f))
}

impl Ui {
    fn item(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(self.window, id).unwrap_or_default() }
    }

    /// Changes a control's text only when needed, to avoid flicker.
    fn set_text(&self, id: i32, text: &str) {
        let h = self.item(id);
        let mut b = [0u16; 400];
        let n = unsafe { GetWindowTextW(h, &mut b) } as usize;
        if String::from_utf16_lossy(&b[..n]) != text {
            let _ = unsafe { SetWindowTextW(h, &HSTRING::from(text)) };
        }
    }

    fn refresh(&self) {
        self.set_text(STATUS, &format!("Ready. On your Mac, connect to:  {}", self.address()));
        self.refresh_pairing();
        self.refresh_devices();
        if self.log_shown.get() {
            self.refresh_log();
        }
    }

    /// What to type on the Mac: this computer's address on its main network.
    fn address(&self) -> String {
        let ip = match self.server.addr.ip() {
            // Choosing a route this way sends nothing.
            IpAddr::V4(v) if v.is_unspecified() => UdpSocket::bind("0.0.0.0:0")
                .and_then(|s| s.connect("192.168.255.254:9").and_then(|_| s.local_addr()))
                .map(|a| a.ip()),
            v => Ok(v),
        };
        match (ip, self.server.addr.port()) {
            (Err(_), _) => "(no network)".into(),
            (Ok(ip), PORT) => ip.to_string(),
            (Ok(ip), port) => format!("{ip}:{port}"),
        }
    }

    fn refresh_pairing(&self) {
        if let Some((code, left)) = self.server.pairing() {
            let s = left.as_secs();
            self.set_text(CODE, &code);
            self.set_text(HINT, &format!("Enter this code on the Mac. It works once and expires in {}:{:02}.", s / 60, s % 60));
            self.set_text(PAIR, "Stop pairing");
            self.pairing_shown.set(true);
            return;
        }
        self.set_text(CODE, "");
        self.set_text(PAIR, "Pair a device");
        if let Some(a) = self.server.just_paired() {
            self.set_text(HINT, &format!("Paired with {}. From now on it connects without a code.", a.ip()));
        } else if self.pairing_shown.get() {
            self.set_text(HINT, "That code no longer works. Click Pair a device for a new one.");
        } else {
            self.set_text(HINT, "Only new devices need a code. Paired ones connect without it.");
        }
    }

    fn refresh_devices(&self) {
        let now = self.server.devices();
        if self.devices.borrow().as_ref() == Some(&now) {
            return;
        }
        let list = self.item(DEVICES);
        unsafe { SendMessageW(list, LVM_DELETEALLITEMS, WPARAM(0), LPARAM(0)) };
        if now.is_empty() {
            add_row(list, 0, "None", "");
        }
        for (i, d) in now.iter().enumerate() {
            add_row(list, i as i32, &d.addr.ip().to_string(), &d.since);
        }
        let tip = match now.first() {
            Some(d) => format!("Deskwire: {} is connected", d.addr.ip()),
            None => "Deskwire: no device connected".into(),
        };
        self.tray(NIM_MODIFY, &tip, None);
        *self.devices.borrow_mut() = Some(now);
    }

    fn refresh_log(&self) {
        let (lines, total) = logbook::since(self.log_seen.get());
        self.log_seen.set(total);
        if lines.is_empty() {
            return;
        }
        let edit = self.item(LOG);
        let text = HSTRING::from(lines.join("\r\n") + "\r\n");
        unsafe {
            let end = GetWindowTextLengthW(edit) as usize;
            SendMessageW(edit, EM_SETSEL, WPARAM(end), LPARAM(end as isize));
            SendMessageW(edit, EM_REPLACESEL, WPARAM(0), LPARAM(text.as_ptr() as isize));
        }
    }

    fn toggle_log(&self) {
        let shown = !self.log_shown.get();
        self.log_shown.set(shown);
        self.set_text(SHOW_LOG, if shown { "Hide log" } else { "Show log" });
        let (w, h) = window_size(self.dpi, if shown { HEIGHT_WITH_LOG } else { HEIGHT });
        unsafe {
            let _ = ShowWindow(self.item(LOG), if shown { SW_SHOW } else { SW_HIDE });
            let _ = SetWindowPos(self.window, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.refresh();
    }

    fn toggle_autostart(&self) {
        let on = !starts_with_windows();
        let ok = set_start_with_windows(on);
        log!("start at sign-in: {}", if !ok { "could not be changed" } else if on { "on" } else { "off" });
        self.show_autostart();
    }

    fn show_autostart(&self) {
        let state = if starts_with_windows() { BST_CHECKED } else { BST_UNCHECKED };
        unsafe { SendMessageW(self.item(AUTOSTART), BM_SETCHECK, WPARAM(state.0 as usize), LPARAM(0)) };
    }

    fn show(&self) {
        self.refresh();
        self.show_autostart();
        unsafe {
            let _ = ShowWindow(self.window, SW_RESTORE);
            let _ = SetForegroundWindow(self.window);
        }
    }

    fn hide(&self) {
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
        if !self.told_hidden.replace(true) {
            let text = "Your Mac can still connect. To stop it, right-click this icon and choose Quit.";
            self.tray(NIM_MODIFY, "Deskwire", Some(text));
        }
    }

    fn tray(&self, action: NOTIFY_ICON_MESSAGE, tip: &str, balloon: Option<&str>) {
        let mut d = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        copy_text(tip, &mut d.szTip);
        if let Some(b) = balloon {
            d.uFlags |= NIF_INFO;
            copy_text("Deskwire is still running", &mut d.szInfoTitle);
            copy_text(b, &mut d.szInfo);
        }
        let _ = unsafe { Shell_NotifyIconW(action, &d) };
    }

    fn tray_menu(&self) {
        unsafe {
            let Ok(m) = CreatePopupMenu() else { return };
            let _ = AppendMenuW(m, MF_STRING, OPEN as usize, w!("Open Deskwire"));
            let _ = AppendMenuW(m, MF_STRING, QUIT as usize, w!("Quit"));
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            // Without this, the menu stays open when clicking elsewhere.
            let _ = SetForegroundWindow(self.window);
            let _ = TrackPopupMenu(m, TPM_RIGHTBUTTON, p.x, p.y, 0, self.window, None);
            let _ = DestroyMenu(m);
        }
    }

    fn quit(&self) {
        self.tray(NIM_DELETE, "", None);
        self.server.stop();
        log!("quit");
        std::process::exit(0);
    }
}

fn copy_text(s: &str, to: &mut [u16]) {
    let n = to.len() - 1;
    for (t, c) in to[..n].iter_mut().zip(s.encode_utf16()) {
        *t = c;
    }
}

fn add_row(list: HWND, row: i32, first: &str, second: &str) {
    for (column, text) in [first, second].into_iter().enumerate() {
        let mut t: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let item = LVITEMW { mask: LVIF_TEXT, iItem: row, iSubItem: column as i32, pszText: PWSTR(t.as_mut_ptr()), ..Default::default() };
        let m = if column == 0 { LVM_INSERTITEMW } else { LVM_SETITEMTEXTW };
        unsafe { SendMessageW(list, m, WPARAM(if column == 0 { 0 } else { row as usize }), LPARAM(&item as *const _ as isize)) };
    }
}

fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, NAME, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

fn set_start_with_windows(on: bool) -> bool {
    unsafe {
        if !on {
            return RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, NAME).is_ok();
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let v: Vec<u16> = format!("\"{}\" --hidden", exe.display()).encode_utf16().chain([0]).collect();
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, NAME, REG_SZ.0, Some(v.as_ptr() as *const _), v.len() as u32 * 2).is_ok()
    }
}

/// Turns on the current look for buttons and lists. That normally takes a
/// manifest inside the program, which needs a resource compiler; Windows'
/// own shell32.dll carries a suitable one.
unsafe fn use_modern_controls() {
    let mut dir = [0u16; 260];
    GetSystemDirectoryW(Some(&mut dir));
    let c = ACTCTXW {
        cbSize: std::mem::size_of::<ACTCTXW>() as u32,
        // Assembly directory, resource name, process default.
        dwFlags: 4 | 8 | 16,
        lpSource: w!("shell32.dll"),
        lpAssemblyDirectory: PCWSTR(dir.as_ptr()),
        lpResourceName: PCWSTR(124 as *const u16),
        ..Default::default()
    };
    if let Ok(h) = CreateActCtxW(&c) {
        let mut cookie = 0;
        let _ = ActivateActCtx(h, &mut cookie);
    }
}

/// The icon that `build.rs` put in the program, at a size Windows asks for.
unsafe fn load_icon(inst: HINSTANCE, size: SYSTEM_METRICS_INDEX) -> Result<HICON> {
    let n = GetSystemMetrics(size);
    Ok(HICON(LoadImageW(inst, PCWSTR(1 as *const u16), IMAGE_ICON, n, n, LR_DEFAULTCOLOR)?.0))
}

fn window_style() -> WINDOW_STYLE {
    WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN
}

fn window_size(dpi: i32, height: i32) -> (i32, i32) {
    let mut r = RECT { left: 0, top: 0, right: WIDTH * dpi / 96, bottom: height * dpi / 96 };
    let _ = unsafe { AdjustWindowRectEx(&mut r, window_style(), false, WINDOW_EX_STYLE(0)) };
    (r.right - r.left, r.bottom - r.top)
}

unsafe fn build(inst: HINSTANCE, server: Arc<Server>) -> Result<()> {
    let icon = load_icon(inst, SM_CXSMICON)?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(on_message),
        hInstance: inst,
        hIcon: load_icon(inst, SM_CXICON)?,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as isize as *mut _),
        lpszClassName: CLASS,
        ..Default::default()
    };
    RegisterClassW(&class);
    let dpi = GetDpiForSystem() as i32;
    let (w, h) = window_size(dpi, HEIGHT);
    let window = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!("Deskwire"), window_style(), CW_USEDEFAULT, CW_USEDEFAULT, w, h, None, None, inst, None)?;

    let font = |size: i32, weight: i32, face| CreateFontW(-size * dpi / 96, 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face);
    let (normal, bold, large) = (font(14, 400, w!("Segoe UI")), font(14, 600, w!("Segoe UI")), font(24, 600, w!("Consolas")));
    let small = font(12, 400, w!("Consolas"));
    let add = |id: i32, class: PCWSTR, text: PCWSTR, style: i32, at: [i32; 4], f: HFONT, ex: WINDOW_EX_STYLE| -> Result<HWND> {
        let [x, y, w, h] = at.map(|v| v * dpi / 96);
        let style = WS_CHILD | WINDOW_STYLE(style as u32);
        let c = CreateWindowExW(ex, class, text, style, x, y, w, h, window, HMENU(id as isize as *mut _), inst, None)?;
        SendMessageW(c, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(1));
        Ok(c)
    };
    let shown = WS_VISIBLE.0 as i32;
    let tab = shown | WS_TABSTOP.0 as i32;
    let (plain, sunken) = (WINDOW_EX_STYLE(0), WS_EX_CLIENTEDGE);
    add(STATUS, w!("STATIC"), w!(""), shown, [16, 16, 528, 22], bold, plain)?;
    add(PAIR, w!("BUTTON"), w!("Pair a device"), tab, [16, 52, 140, 34], normal, plain)?;
    add(CODE, w!("EDIT"), w!(""), tab | ES_READONLY, [176, 54, 368, 32], large, plain)?;
    add(HINT, w!("STATIC"), w!(""), shown, [16, 96, 528, 22], normal, plain)?;
    add(105, w!("STATIC"), w!("Connected devices"), shown, [16, 134, 528, 22], bold, plain)?;
    let list_style = tab | (LVS_REPORT | LVS_SINGLESEL | LVS_NOSORTHEADER) as i32;
    let list = add(DEVICES, w!("SysListView32"), w!(""), list_style, [16, 160, 528, 104], normal, sunken)?;
    add(AUTOSTART, w!("BUTTON"), w!("Start when I sign in to Windows"), tab | BS_CHECKBOX, [16, 280, 528, 24], normal, plain)?;
    add(SHOW_LOG, w!("BUTTON"), w!("Show log"), tab, [16, 320, 140, 34], normal, plain)?;
    add(QUIT, w!("BUTTON"), w!("Quit"), tab, [404, 320, 140, 34], normal, plain)?;
    let log_style = WS_TABSTOP.0 as i32 | (WS_VSCROLL | WS_HSCROLL).0 as i32 | ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL;
    let log = add(LOG, w!("EDIT"), w!(""), log_style, [16, 370, 528, 246], small, sunken)?;
    SendMessageW(log, EM_SETLIMITTEXT, WPARAM(0), LPARAM(0));

    SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, WPARAM(0), LPARAM(LVS_EX_FULLROWSELECT as isize));
    for (i, (name, width)) in [(w!("Address"), 300), (w!("Connected at"), 200)].into_iter().enumerate() {
        let c = LVCOLUMNW { mask: LVCF_TEXT | LVCF_WIDTH, cx: width * dpi / 96, pszText: PWSTR(name.0 as *mut _), ..Default::default() };
        SendMessageW(list, LVM_INSERTCOLUMNW, WPARAM(i), LPARAM(&c as *const _ as isize));
    }

    SendMessageW(window, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
    let ui = Ui {
        server,
        window,
        icon,
        dpi,
        log_shown: Cell::new(false),
        log_seen: Cell::new(0),
        pairing_shown: Cell::new(false),
        told_hidden: Cell::new(false),
        devices: RefCell::new(None),
        taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
    };
    ui.tray(NIM_ADD, "Deskwire", None);
    ui.refresh();
    UI.with(|u| u.set(ui).ok());
    SetTimer(window, 1, 500, None);
    Ok(())
}

unsafe extern "system" fn on_message(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let done = with_ui(|ui| {
        match msg {
            WM_TIMER => ui.refresh(),
            WM_COMMAND => match (wp.0 & 0xFFFF) as i32 {
                PAIR if ui.server.pairing().is_some() => {
                    ui.server.close_pairing();
                    ui.pairing_shown.set(false);
                    ui.refresh();
                }
                PAIR => {
                    ui.server.open_pairing();
                    ui.refresh();
                }
                AUTOSTART => ui.toggle_autostart(),
                SHOW_LOG => ui.toggle_log(),
                OPEN => ui.show(),
                QUIT => ui.quit(),
                _ => return false,
            },
            WM_CLOSE => ui.hide(),
            // Windows is signing out or shutting down.
            WM_ENDSESSION if wp.0 != 0 => ui.quit(),
            WM_SHOW => ui.show(),
            WM_TRAY => match lp.0 as u32 {
                WM_LBUTTONUP => ui.show(),
                WM_RBUTTONUP => ui.tray_menu(),
                _ => {}
            },
            m if m == ui.taskbar_created => ui.tray(NIM_ADD, "Deskwire", None),
            _ => return false,
        }
        true
    });
    if done == Some(true) { LRESULT(0) } else { DefWindowProcW(h, msg, wp, lp) }
}

fn complain(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Deskwire"), MB_OK | MB_ICONERROR) };
}

/// Asks a running copy to quit, and waits up to 5 seconds for it to go.
fn quit_running() {
    unsafe {
        let Ok(first) = FindWindowW(CLASS, None) else { return };
        let _ = PostMessageW(first, WM_COMMAND, WPARAM(QUIT as usize), LPARAM(0));
        for _ in 0..50 {
            if !IsWindow(first).as_bool() {
                // Its program file stays in use a moment longer.
                std::thread::sleep(std::time::Duration::from_millis(300));
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

fn main() {
    let (mut bind, mut hidden) = (None, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--hidden" => hidden = true,
            "--bind" => bind = args.next(),
            "--quit" => return quit_running(),
            _ => return complain("Usage: deskwire-app [--hidden] [--quit] [--bind ADDRESS:PORT]"),
        }
    }
    unsafe {
        if bind.is_none() {
            if let Ok(first) = FindWindowW(CLASS, None) {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = PostMessageW(first, WM_SHOW, WPARAM(0), LPARAM(0));
                return;
            }
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        use_modern_controls();
    }
    let _ = std::fs::create_dir_all(home());
    logbook::save_to(&home().join("log.txt"));
    std::panic::set_hook(Box::new(|p| log!("internal error: {p}")));

    let bind = bind.unwrap_or_else(|| format!("0.0.0.0:{PORT}"));
    let server = match Server::start(&bind, 60) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            return complain("Deskwire is already running, perhaps in a terminal window. Close that one first, then open this again.");
        }
        Err(e) => return complain(&format!("Deskwire could not start: {e}")),
    };
    unsafe {
        let built = GetModuleHandleW(None).and_then(|m| build(m.into(), server));
        if let Err(e) = built {
            return complain(&format!("Deskwire could not open its window: {e}"));
        }
        if !hidden {
            with_ui(|ui| ui.show());
        }
        let window = with_ui(|ui| ui.window).unwrap_or_default();
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            if !IsDialogMessageW(window, &m).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}
