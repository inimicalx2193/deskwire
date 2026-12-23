//! The optional Windows service. Ordinary programs cannot see or control
//! administrator windows, admin prompts or the lock screen; the system can.
//!
//! The service itself only starts and stops the host, with the system's
//! rights, on whichever session is on screen. Everything it uses is in
//! Program Files, where only administrators can change things. Its keys and
//! paired devices are separate from the ordinary app's, because any program
//! the user runs could have changed those.

use crate::{control, log, logbook, server::Server, user};
use deskwire_core::PORT;
use std::{
    ffi::c_void,
    io::{Error, ErrorKind, Result},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{w, GUID, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW, DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary,
            TokenSessionId, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ALL_ACCESS,
        },
        Storage::FileSystem::CreateDirectoryW,
        System::{
            Com::CoTaskMemFree,
            JobObjects::*,
            RemoteDesktop::WTSGetActiveConsoleSessionId,
            Services::*,
            Threading::*,
        },
        UI::Shell::{FOLDERID_ProgramFiles, FOLDERID_System, SHGetKnownFolderPath, KF_FLAG_DEFAULT},
    },
};

const NAME: PCWSTR = w!("Deskwire");
const RULE: &str = "name=Deskwire service";
const NO_WINDOW: u32 = 0x0800_0000;

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// True in the program that the service runs.
pub fn active() -> bool {
    ACTIVE.load(SeqCst)
}

fn known_folder(id: &GUID) -> PathBuf {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).expect("a standard Windows folder");
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s.into()
    }
}

fn folder() -> PathBuf {
    known_folder(&FOLDERID_ProgramFiles).join("Deskwire")
}

/// The service's keys, paired devices and log.
pub fn data() -> PathBuf {
    folder().join("data")
}

fn program() -> PathBuf {
    folder().join("Deskwire-service.exe")
}

/// Turns a security description into what Windows wants. Used a few times
/// per run, so the memory is never freed.
pub fn security(sddl: &str, inherit: bool) -> windows::core::Result<SECURITY_ATTRIBUTES> {
    let mut d = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), 1, &mut d, None)? };
    Ok(SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: d.0, bInheritHandle: inherit.into() })
}

/// Closes a service handle when dropped.
struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager(access: u32) -> windows::core::Result<Sc> {
    unsafe { OpenSCManagerW(None, None, access).map(Sc) }
}

fn open(access: u32) -> windows::core::Result<Sc> {
    unsafe { OpenServiceW(manager(SC_MANAGER_CONNECT)?.0, NAME, access).map(Sc) }
}

pub fn installed() -> bool {
    open(SERVICE_QUERY_STATUS).is_ok()
}

/// True if the service runs a different build than this program.
pub fn outdated() -> bool {
    let read = |p: PathBuf| std::fs::read(p).ok();
    match (read(program()), std::env::current_exe().ok().and_then(read)) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

fn stop(s: &Sc) -> Result<()> {
    let mut st = SERVICE_STATUS::default();
    unsafe {
        let _ = ControlService(s.0, SERVICE_CONTROL_STOP, &mut st);
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(15) {
            QueryServiceStatus(s.0, &mut st)?;
            if st.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    Err(Error::other("the service did not stop"))
}

/// Repeats while a file that was just in use is still locked.
fn patiently<T>(f: impl Fn() -> Result<T>) -> Result<T> {
    for _ in 0..50 {
        match f() {
            Err(e) if e.kind() != ErrorKind::NotFound => thread::sleep(Duration::from_millis(100)),
            r => return r,
        }
    }
    f()
}

fn netsh(args: &[&str]) -> Result<bool> {
    let exe = known_folder(&FOLDERID_System).join("netsh.exe");
    let o = Command::new(exe).args(["advfirewall", "firewall"]).args(args).creation_flags(NO_WINDOW).output()?;
    Ok(o.status.success())
}

/// Adds the service or replaces it with this build, then starts it. Needs an
/// administrator.
pub fn install() -> Result<()> {
    let old = open(SERVICE_ALL_ACCESS).ok();
    if let Some(s) = &old {
        stop(s)?;
    }
    std::fs::create_dir_all(folder())?;
    let me = std::env::current_exe()?;
    patiently(|| std::fs::copy(&me, program()))?;
    if !data().exists() {
        // The system and administrators only, as it holds the private key.
        let sa = security("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", false)?;
        unsafe { CreateDirectoryW(&HSTRING::from(data().as_path()), Some(&sa))? };
    }
    // Let in devices on the same network. The host refuses others as well.
    let _ = netsh(&["delete", "rule", RULE]);
    let (program_arg, port) = (format!("program={}", program().display()), format!("localport={PORT}"));
    if !netsh(&["add", "rule", RULE, "dir=in", "action=allow", &program_arg, "protocol=TCP", &port, "remoteip=localsubnet", "profile=any"])? {
        return Err(Error::other("Windows did not accept the firewall rule"));
    }
    let s = match old {
        Some(s) => s,
        None => create()?,
    };
    unsafe { StartServiceW(s.0, None)? };
    Ok(())
}

fn create() -> Result<Sc> {
    let command = HSTRING::from(format!("\"{}\" --service", program().display()));
    unsafe {
        let m = manager(SC_MANAGER_CREATE_SERVICE)?;
        let s = Sc(CreateServiceW(
            m.0,
            NAME,
            NAME,
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            &command,
            None,
            None,
            None,
            None,
            None,
        )?);
        let mut text: Vec<u16> = "Lets paired devices control administrator windows, admin prompts and the lock screen.\0".encode_utf16().collect();
        let d = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
        let _ = ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DESCRIPTION, Some(&d as *const _ as *const c_void));
        let mut again = SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 };
        let f = SERVICE_FAILURE_ACTIONSW { dwResetPeriod: 86400, cActions: 1, lpsaActions: &mut again, ..Default::default() };
        let _ = ChangeServiceConfig2W(s.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some(&f as *const _ as *const c_void));
        Ok(s)
    }
}

/// Removes the service with its keys and paired devices. Needs an
/// administrator.
pub fn remove() -> Result<()> {
    if let Ok(s) = open(SERVICE_ALL_ACCESS) {
        stop(&s)?;
        unsafe { DeleteService(s.0)? };
    }
    let _ = netsh(&["delete", "rule", RULE]);
    let gone = |r: Result<()>| match r {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        r => r,
    };
    gone(patiently(|| std::fs::remove_file(program())))?;
    gone(patiently(|| std::fs::remove_dir_all(data())))?;
    // Only goes if nothing else is in it.
    let _ = std::fs::remove_dir(folder());
    Ok(())
}

static STATUS: AtomicUsize = AtomicUsize::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let s = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWaitHint: 10000,
        ..Default::default()
    };
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(STATUS.load(SeqCst) as *mut _), &s) };
}

/// Called by Windows to run the service. Returns once it has stopped.
pub fn run() -> windows::core::Result<()> {
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(NAME.0 as *mut _), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
}

unsafe extern "system" fn on_control(code: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        report(SERVICE_STOP_PENDING);
        STOPPING.store(true, SeqCst);
    }
    0
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    let Ok(h) = RegisterServiceCtrlHandlerExW(NAME, Some(on_control), None) else { return };
    STATUS.store(h.0 as usize, SeqCst);
    report(SERVICE_RUNNING);
    logbook::save_to(&data().join("service.txt"));
    if let Err(e) = supervise() {
        log!("the service stopped: {e}");
    }
    report(SERVICE_STOPPED);
}

/// The host, running on one session.
struct Host {
    session: u32,
    process: HANDLE,
    stop: HANDLE,
}

impl Host {
    unsafe fn start(session: u32, job: HANDLE) -> windows::core::Result<Self> {
        let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, bInheritHandle: true.into(), ..Default::default() };
        let stop = CreateEventW(Some(&sa), true, false, None)?;
        let r = Self::launch(session, job, stop);
        if r.is_err() {
            let _ = CloseHandle(stop);
        }
        r.map(|process| Self { session, process, stop })
    }

    unsafe fn launch(session: u32, job: HANDLE, stop: HANDLE) -> windows::core::Result<HANDLE> {
        let (mut own, mut token) = (HANDLE::default(), HANDLE::default());
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
        let r = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut token);
        let _ = CloseHandle(own);
        r?;
        let mut command: Vec<u16> = format!("\"{}\" --serve {}\0", program().display(), stop.0 as usize).encode_utf16().collect();
        let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
        let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        let r = SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const _, 4).and_then(|_| {
            // Suspended until it is in the job, which ends it if we crash.
            let flags = CREATE_NO_WINDOW | CREATE_SUSPENDED;
            CreateProcessAsUserW(token, None, PWSTR(command.as_mut_ptr()), None, None, true, flags, None, &HSTRING::from(folder().as_path()), &si, &mut pi)
        });
        let _ = CloseHandle(token);
        r?;
        let joined = AssignProcessToJobObject(job, pi.hProcess);
        if joined.is_ok() {
            ResumeThread(pi.hThread);
        } else {
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hProcess);
        }
        let _ = CloseHandle(pi.hThread);
        joined.map(|_| pi.hProcess)
    }

    fn running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }
}

impl Drop for Host {
    /// Gives it a moment to release held keys.
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop);
            if WaitForSingleObject(self.process, 4000) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(self.process, 1);
                WaitForSingleObject(self.process, 2000);
            }
            let _ = CloseHandle(self.process);
            let _ = CloseHandle(self.stop);
        }
    }
}

/// Keeps the host running on the session that is on screen.
unsafe fn supervise() -> windows::core::Result<()> {
    let job = CreateJobObjectW(None, None)?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, size_of_val(&limits) as u32)?;
    let mut host: Option<Host> = None;
    let mut next_try = Instant::now();
    while !STOPPING.load(SeqCst) {
        let session = WTSGetActiveConsoleSessionId();
        if host.as_ref().is_some_and(|h| h.session != session || !h.running()) {
            log!("the host on session {} ended or is no longer on screen", host.as_ref().unwrap().session);
            host = None;
        }
        // No session is on screen for a moment while switching users.
        if host.is_none() && session != u32::MAX && Instant::now() >= next_try {
            next_try = Instant::now() + Duration::from_secs(2);
            match Host::start(session, job) {
                Ok(h) => host = Some(h),
                Err(e) => log!("the host could not start on session {session}: {e}"),
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
    drop(host);
    Ok(())
}

/// Runs the host for the service until the event `stop` is set.
pub fn serve(stop: usize) {
    static LOGGED: OnceLock<()> = OnceLock::new();
    ACTIVE.store(true, SeqCst);
    logbook::save_to(&data().join("log.txt"));
    std::panic::set_hook(Box::new(|p| log!("internal error: {p}")));
    let stop = HANDLE(stop as *mut _);
    let _ = user::keep(stop);
    let stopped = |ms| unsafe { WaitForSingleObject(stop, ms) != WAIT_TIMEOUT };
    let server = loop {
        match Server::start(&format!("0.0.0.0:{PORT}"), 60) {
            Ok(s) => break s,
            // The ordinary app closes once it sees the service.
            Err(e) => drop(LOGGED.get_or_init(|| log!("waiting to start: {e}"))),
        }
        if stopped(1000) {
            return;
        }
    };
    control::serve(server.clone());
    stopped(INFINITE);
    server.stop();
    log!("stopped");
}
