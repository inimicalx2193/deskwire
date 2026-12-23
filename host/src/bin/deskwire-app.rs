//! The Windows app: pairing codes, connected devices and the log, in a window
//! that hides to an icon near the clock.
//!
//! Usage: deskwire-app [--hidden] [--bind ADDR:PORT]
//!        deskwire-app --quit          (ends the running one; used by the installer)
//!        deskwire-app --replace       (the same, then starts)
//!        deskwire-app --service-on    (adds or updates the service; as administrator)
//!        deskwire-app --service-off   (removes it; as administrator)
//!        deskwire-app --service-pair  (shows a pairing code; as administrator)
//! Windows itself runs --service, which runs --serve, which runs --clipboard.

#![windows_subsystem = "windows"]

use deskwire_core::PORT;
use deskwire_host::{
    clip,
    control::{self, Status},
    log, logbook,
    server::{home, Device, Server},
    service,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    net::{IpAddr, UdpSocket},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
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
const SERVICE: i32 = 112;

const WIDTH: i32 = 560;
const HEIGHT: i32 = 402;
const HEIGHT_WITH_LOG: i32 = 662;

/// Who lets devices in: this program, or the Windows service.
enum Host {
    Own(Arc<Server>),
    /// Its latest status, or None while it does not answer.
    Service(Arc<Mutex<Option<Status>>>),
}

impl Host {
    /// Keeps asking the service for its status and new log lines.
    fn service() -> Self {
        let latest = Arc::new(Mutex::new(None));
        let to = latest.clone();
        thread::spawn(move || {
            let mut seen = 0;
            loop {
                let r = control::status(seen).ok();
                if let Some((_, lines, total)) = &r {
                    // Fewer lines than before means it was restarted.
                    seen = if *total < seen { 0 } else { *total };
                    lines.iter().cloned().for_each(logbook::show);
                }
                *to.lock().unwrap() = r.map(|r| r.0);
                thread::sleep(Duration::from_millis(500));
            }
        });
        Self::Service(latest)
    }

    fn status(&self) -> Option<Status> {
        match self {
            Self::Own(s) => Some(s.status()),
            Self::Service(s) => s.lock().unwrap().clone(),
        }
    }
}

struct Ui {
    host: Host,
    status: RefCell<Status>,
    /// Counts refreshes, for checks that need not happen each time.
    ticks: Cell<u32>,
    /// Switch between the app and the service as host. Off for tests.
    may_switch: bool,
    service_old: Cell<bool>,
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

    fn by_service(&self) -> bool {
        matches!(self.host, Host::Service(_))
    }

    fn refresh(&self) {
        if self.may_switch && service::installed() != self.by_service() {
            self.start_again();
        }
        let status = self.host.status();
        let text = match status {
            Some(_) => "Ready. On your Mac, connect to:  ",
            None => "Waiting for the Deskwire service to start...",
        };
        *self.status.borrow_mut() = status.unwrap_or_default();
        self.set_text(STATUS, &format!("{text}{}", self.address()));
        self.refresh_service();
        self.refresh_pairing();
        self.refresh_devices();
        if self.log_shown.get() {
            self.refresh_log();
        }
    }

    /// What to type on the Mac: this computer's address on its main network.
    fn address(&self) -> String {
        let Some(addr) = self.status.borrow().addr else { return String::new() };
        let ip = match addr.ip() {
            // Choosing a route this way sends nothing.
            IpAddr::V4(v) if v.is_unspecified() => UdpSocket::bind("0.0.0.0:0")
                .and_then(|s| s.connect("192.168.255.254:9").and_then(|_| s.local_addr()))
                .map(|a| a.ip()),
            v => Ok(v),
        };
        match (ip, addr.port()) {
            (Err(_), _) => "(no network)".into(),
            (Ok(ip), PORT) => ip.to_string(),
            (Ok(ip), port) => format!("{ip}:{port}"),
        }
    }

    fn refresh_pairing(&self) {
        let status = self.status.borrow().clone();
        if let Some((s, code)) = status.pairing {
            self.set_text(CODE, code.as_deref().unwrap_or("(see the other window)"));
            self.set_text(HINT, &format!("Enter this code on the Mac. It works once and expires in {}:{:02}.", s / 60, s % 60));
            self.set_text(PAIR, if self.by_service() { "New code" } else { "Stop pairing" });
            self.pairing_shown.set(true);
            return;
        }
        self.set_text(CODE, "");
        self.set_text(PAIR, "Pair a device");
        if let Some(a) = status.just_paired {
            self.set_text(HINT, &format!("Paired with {}. From now on it connects without a code.", a.ip()));
        } else if self.pairing_shown.get() {
            self.set_text(HINT, "That code no longer works. Click Pair a device for a new one.");
        } else if self.by_service() && status.addr.is_some() && status.paired == 0 {
            self.set_text(HINT, "No device is paired yet. Click Pair a device to get a code.");
        } else {
            self.set_text(HINT, "Only new devices need a code. Paired ones connect without it.");
        }
    }

    fn refresh_devices(&self) {
        let now = self.status.borrow().devices.clone();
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

    fn refresh_service(&self) {
        let n = self.ticks.get();
        self.ticks.set(n.wrapping_add(1));
        if n % 20 == 0 {
            self.service_old.set(self.by_service() && service::outdated());
        }
        let text = "Also control Task Manager, admin prompts and the lock screen";
        self.set_text(SERVICE, &if self.service_old.get() { format!("{text} (click to update)") } else { text.into() });
        let state = if self.by_service() { BST_CHECKED } else { BST_UNCHECKED };
        unsafe {
            if SendMessageW(self.item(SERVICE), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != state.0 as isize {
                SendMessageW(self.item(SERVICE), BM_SETCHECK, WPARAM(state.0 as usize), LPARAM(0));
            }
        }
        self.set_text(QUIT, if self.by_service() { "Close" } else { "Quit" });
    }

    fn toggle_service(&self) {
        let (question, option) = match (self.by_service(), self.service_old.get()) {
            (true, true) => ("Update the Deskwire service to this version?\n\nWindows will ask for your permission. A connected device is disconnected for a moment.", "--service-on"),
            (true, false) => (
                "Stop controlling Task Manager, admin prompts and the lock screen?\n\n\
                This removes the Deskwire service and its paired devices. Devices you paired before you turned it on may need pairing again.",
                "--service-off",
            ),
            (false, _) => (
                "Let paired devices control Task Manager, other administrator windows, admin prompts and the lock screen?\n\n\
                This adds a Windows service with full rights over this computer. It starts with Windows, even before you sign in, and accepts \
                devices on your own network that you have paired. Anyone using a paired device can then approve admin prompts here, \
                so only pair devices you trust.\n\n\
                Windows will ask for your permission. Then you pair your Mac again, once.",
                "--service-on",
            ),
        };
        let style = MB_YESNO | MB_ICONQUESTION;
        if unsafe { MessageBoxW(self.window, &HSTRING::from(question), w!("Deskwire"), style) } == IDYES {
            self.run_as_admin(option);
        }
    }

    /// Starts this program again as administrator, for one task.
    fn run_as_admin(&self, option: &str) {
        let Ok(exe) = std::env::current_exe() else { return };
        // Fails if the user says no, which needs no message.
        unsafe { ShellExecuteW(self.window, w!("runas"), &HSTRING::from(exe.as_path()), &HSTRING::from(option), None, SW_SHOWNORMAL) };
    }

    /// Replaces this window with a new one, as the service came or went.
    fn start_again(&self) {
        let Ok(exe) = std::env::current_exe() else { return };
        let mut c = std::process::Command::new(exe);
        c.arg("--replace");
        if !unsafe { IsWindowVisible(self.window) }.as_bool() {
            c.arg("--hidden");
        }
        if c.spawn().is_ok() {
            self.quit();
        }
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
            let text = if self.by_service() {
                "Your Mac can still connect, through the Deskwire service."
            } else {
                "Your Mac can still connect. To stop it, right-click this icon and choose Quit."
            };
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
            let _ = AppendMenuW(m, MF_STRING, QUIT as usize, if self.by_service() { w!("Close (your Mac can still connect)") } else { w!("Quit") });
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
        if let Host::Own(s) = &self.host {
            s.stop();
        }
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

unsafe fn build(inst: HINSTANCE, host: Host, may_switch: bool) -> Result<()> {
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
    add(SERVICE, w!("BUTTON"), w!(""), tab | BS_CHECKBOX, [16, 308, 528, 24], normal, plain)?;
    add(SHOW_LOG, w!("BUTTON"), w!("Show log"), tab, [16, 350, 140, 34], normal, plain)?;
    add(QUIT, w!("BUTTON"), w!("Quit"), tab, [404, 350, 140, 34], normal, plain)?;
    let log_style = WS_TABSTOP.0 as i32 | (WS_VSCROLL | WS_HSCROLL).0 as i32 | ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL;
    let log = add(LOG, w!("EDIT"), w!(""), log_style, [16, 400, 528, 246], small, sunken)?;
    SendMessageW(log, EM_SETLIMITTEXT, WPARAM(0), LPARAM(0));

    SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, WPARAM(0), LPARAM(LVS_EX_FULLROWSELECT as isize));
    for (i, (name, width)) in [(w!("Address"), 300), (w!("Connected at"), 200)].into_iter().enumerate() {
        let c = LVCOLUMNW { mask: LVCF_TEXT | LVCF_WIDTH, cx: width * dpi / 96, pszText: PWSTR(name.0 as *mut _), ..Default::default() };
        SendMessageW(list, LVM_INSERTCOLUMNW, WPARAM(i), LPARAM(&c as *const _ as isize));
    }

    SendMessageW(window, WM_SETICON, WPARAM(ICON_SMALL as usize), LPARAM(icon.0 as isize));
    let ui = Ui {
        host,
        status: RefCell::default(),
        ticks: Cell::new(0),
        may_switch,
        service_old: Cell::new(false),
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
                PAIR => {
                    match &ui.host {
                        Host::Service(_) => ui.run_as_admin("--service-pair"),
                        Host::Own(s) if s.pairing().is_some() => {
                            s.close_pairing();
                            ui.pairing_shown.set(false);
                        }
                        Host::Own(s) => drop(s.open_pairing()),
                    }
                    ui.refresh();
                }
                SERVICE => ui.toggle_service(),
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

/// Adds or updates the service, then offers a code if nothing is paired.
fn service_on() -> std::io::Result<()> {
    service::install()?;
    let t = Instant::now();
    loop {
        match control::status(0) {
            Ok((s, ..)) if s.paired > 0 => return Ok(()),
            Ok(_) => return service_pair(),
            Err(e) if t.elapsed() > Duration::from_secs(30) => return Err(std::io::Error::new(e.kind(), format!("the service does not answer ({e})"))),
            Err(_) => thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn service_pair() -> std::io::Result<()> {
    let code = control::pair()?;
    let text = format!("Enter this code on your Mac:\n\n{code}\n\nIt works once, within 10 minutes.");
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Pair a device with Deskwire"), MB_OK | MB_SETFOREGROUND | MB_TOPMOST) };
    Ok(())
}

/// Does a task that needs an administrator, and tells the user if it fails.
fn as_admin(task: impl FnOnce() -> std::io::Result<()>) {
    if let Err(e) = task() {
        complain(&format!("That did not work: {e}"));
        std::process::exit(1);
    }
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
    let (mut bind, mut hidden, mut replace) = (None, false, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--hidden" => hidden = true,
            "--bind" => bind = args.next(),
            "--quit" => return quit_running(),
            "--replace" => replace = true,
            "--service" => return drop(service::run()),
            "--serve" => return args.next().and_then(|h| h.parse().ok()).map(service::serve).unwrap_or_default(),
            "--clipboard" => return clip::run_helper(),
            "--service-on" => return as_admin(service_on),
            "--service-off" => return as_admin(service::remove),
            "--service-pair" => return as_admin(service_pair),
            _ => return complain("Usage: deskwire-app [--hidden] [--quit] [--bind ADDRESS:PORT]"),
        }
    }
    if replace {
        quit_running();
    }
    let may_switch = bind.is_none();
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
    let by_service = may_switch && service::installed();
    let _ = std::fs::create_dir_all(home());
    if !by_service {
        logbook::save_to(&home().join("log.txt"));
    }
    std::panic::set_hook(Box::new(|p| log!("internal error: {p}")));

    let bind = bind.unwrap_or_else(|| format!("0.0.0.0:{PORT}"));
    let began = Instant::now();
    let start = || loop {
        match Server::start(&bind, 60) {
            // What this replaces may still be closing.
            Err(e) if replace && e.kind() == std::io::ErrorKind::AddrInUse && began.elapsed() < Duration::from_secs(10) => {
                thread::sleep(Duration::from_millis(200));
            }
            r => return r,
        }
    };
    let host = match if by_service { Ok(Host::service()) } else { start().map(Host::Own) } {
        Ok(h) => h,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            return complain("Deskwire is already running, perhaps in a terminal window. Close that one first, then open this again.");
        }
        Err(e) => return complain(&format!("Deskwire could not start: {e}")),
    };
    unsafe {
        let built = GetModuleHandleW(None).and_then(|m| build(m.into(), host, may_switch));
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
