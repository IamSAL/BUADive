//! The helper on a PC: a service that waits for the lock, and the program it then starts on the lock screen.
//!
//! - Both are a copy of Dive in Program Files, where only an administrator can change it. Dive's own folder
//!   belongs to the user, so Windows must not run anything from there with more rights than the user has.
//! - It only works while the session is locked. Windows' questions for permission look the same to a program, and
//!   if it answered those, any program could allow itself everything.
//! - It talks over a pipe that only this user can open, under a name that only an administrator can take.
use super::{LockScreen, serve};
use crate::phone::control::{Mac, ThisMac};
use anyhow::{Context, Result, bail, ensure};
use buadive_cursor::remote::{follow_desktops, session_locked};
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, LazyLock, mpsc};
use std::time::{Duration, Instant};
use tokio::net::windows::named_pipe::{NamedPipeClient, ServerOptions};
use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_SERVICE_DOES_NOT_EXIST, HANDLE, HLOCAL, LocalFree, NO_ERROR};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{
    DuplicateTokenEx, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SecurityIdentification, SetTokenInformation,
    TOKEN_ALL_ACCESS, TokenPrimary, TokenSessionId,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_APPEND_DATA, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId, WTSQueryUserToken, WTSSESSION_NOTIFICATION};
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcessToken, PROCESS_INFORMATION,
    STARTUPINFOW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, WTS_SESSION_LOCK};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

/// The number changes when the two sides no longer understand each other. Then the old helper counts as none.
const SERVICE: PCWSTR = w!("BUADiveLockScreen1");
const FOLDER: &str = "BUA Dive Lock Screen";
const PROGRAM: &str = "buadive.exe";
/// Everything but making pipes of this name.
const PIPE_RIGHTS: u32 = (FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0) & !FILE_APPEND_DATA.0;
/// Until Windows says that it is locked, and until the helper is there.
const LOCKING: Duration = Duration::from_secs(1);
const STARTING: Duration = Duration::from_secs(8);
const LOOK: Duration = Duration::from_millis(50);
const STOPPING: Duration = Duration::from_secs(10);
/// How often a helper that crashed is started again during one lock.
const STARTS: u32 = 5;
const PHONES: usize = 8;

fn pipe(session: u32) -> String {
    format!(r"\\.\pipe\ProtectedPrefix\Administrators\BUA Dive lock screen {session}")
}

fn session() -> Result<u32> {
    let mut session = 0;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session)? };
    Ok(session)
}

// ---- Dive's side ----

/// The locked screen, or the PC itself if it was unlocked meanwhile. `None` without a helper, and while
/// something else covers the screen.
pub(in crate::phone) async fn helper() -> Option<Arc<dyn Mac>> {
    if !installed() { return None; }
    let since = Instant::now();
    while since.elapsed() < STARTING {
        if !ThisMac.locked() { return Some(Arc::new(ThisMac)); }
        if session_locked() == Some(true) {
            match open().await {
                Ok(screen) => return Some(Arc::new(screen)),
                Err(e) => tracing::debug!("The lock screen's helper isn't there yet: {e:#}"),
            }
        } else if since.elapsed() >= LOCKING {
            return None;
        }
        tokio::time::sleep(LOOK).await;
    }
    tracing::warn!("The lock screen's helper didn't start");
    None
}

async fn open() -> Result<LockScreen> {
    let client = unsafe {
        let file = CreateFileW(
            &HSTRING::from(pipe(session()?)), PIPE_RIGHTS, FILE_SHARE_NONE, None, OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, HANDLE::default(),
        )?;
        NamedPipeClient::from_raw_handle(file.0)?
    };
    tokio::time::timeout(LOCKING, LockScreen::open(client)).await?
}

/// Whether phones can use the PC now that it is locked.
pub fn ready() -> bool {
    session_locked() == Some(true) && installed()
}

pub fn installed() -> bool {
    let mut status = SERVICE_STATUS::default();
    (|| unsafe {
        let manager = Service(OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?);
        let service = Service(OpenServiceW(manager.0, SERVICE, SERVICE_QUERY_STATUS)?);
        QueryServiceStatus(service.0, &mut status)
    })().is_ok() && status.dwCurrentState == SERVICE_RUNNING
}

/// Puts the helper in place or takes it away. Windows asks the user, and this waits for the answer.
pub fn change(on: bool) -> Result<()> {
    let program = HSTRING::from(std::env::current_exe()?.as_path());
    let what = if on { w!("lock-screen install") } else { w!("lock-screen uninstall") };
    unsafe {
        let mut run = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"), lpFile: PCWSTR(program.as_ptr()), lpParameters: what, nShow: SW_HIDE.0, ..Default::default()
        };
        if let Err(e) = ShellExecuteExW(&mut run) {
            if e.code() == ERROR_CANCELLED.to_hresult() { bail!("Windows needs your permission for this."); }
            return Err(e).context("Windows didn't ask for permission");
        }
        let process = OwnedHandle::from_raw_handle(run.hProcess.0);
        ensure!(ended(&process)? == 0, "Windows didn't let Dive finish it.");
    }
    ensure!(installed() == on, "Restart the PC, then try again.");
    Ok(())
}

// ---- in other processes: as administrator, and as Windows itself ----

/// `buadive lock-screen …`
pub fn run(rt: &tokio::runtime::Runtime, what: &str) -> Result<()> {
    match what {
        "install" => install(),
        "uninstall" => uninstall(),
        "service" => unsafe {
            let mut name: Vec<u16> = SERVICE.as_wide().iter().copied().chain([0]).collect();
            let table = [SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service) }, Default::default()];
            Ok(StartServiceCtrlDispatcherW(table.as_ptr())?)
        },
        _ => rt.block_on(show()),
    }
}

struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) { let _ = unsafe { CloseServiceHandle(self.0) }; }
}

/// Not from the environment, which the user can change.
fn folder() -> Result<PathBuf> {
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, HANDLE::default())?;
        let text = path.to_string();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(text?).join(FOLDER))
    }
}

fn install() -> Result<()> {
    uninstall()?;
    let folder = folder()?;
    std::fs::create_dir_all(&folder)?;
    let program = folder.join(PROGRAM);
    std::fs::copy(std::env::current_exe()?, &program)?;
    let command = HSTRING::from(format!("\"{}\" lock-screen service", program.display()));
    unsafe {
        let manager = Service(OpenSCManagerW(None, None, SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?);
        let service = Service(CreateServiceW(
            manager.0, SERVICE, w!("BUA Dive lock screen"), SERVICE_CHANGE_CONFIG | SERVICE_START | SERVICE_QUERY_STATUS, SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START, SERVICE_ERROR_NORMAL, &command, None, None, None, None, None,
        )?);
        let mut about: Vec<u16> = "Lets phones that may control this PC see and unlock its lock screen.\0".encode_utf16().collect();
        let about = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(about.as_mut_ptr()) };
        ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some((&raw const about).cast()))?;
        StartServiceW(service.0, None)?;
        wait_for(&service, SERVICE_RUNNING)
    }
}

fn uninstall() -> Result<()> {
    unsafe {
        let manager = Service(OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?);
        match OpenServiceW(manager.0, SERVICE, SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE) {
            Ok(service) => {
                let service = Service(service);
                // Fails when it has stopped already.
                let _ = ControlService(service.0, SERVICE_CONTROL_STOP, &mut SERVICE_STATUS::default());
                wait_for(&service, SERVICE_STOPPED)?;
                DeleteService(service.0)?;
            }
            Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {}
            Err(e) => return Err(e.into()),
        }
    }
    remove(&folder()?)
}

const DELETE: u32 = windows::Win32::Storage::FileSystem::DELETE.0;

/// Windows lets go of a program's file a moment after it has ended.
fn remove(folder: &Path) -> Result<()> {
    let since = Instant::now();
    loop {
        match std::fs::remove_dir_all(folder) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) if since.elapsed() < STOPPING => std::thread::sleep(LOOK),
            done => return done.context("The old helper can't be removed"),
        }
    }
}

fn wait_for(service: &Service, state: SERVICE_STATUS_CURRENT_STATE) -> Result<()> {
    let since = Instant::now();
    let mut status = SERVICE_STATUS::default();
    loop {
        unsafe { QueryServiceStatus(service.0, &mut status)? };
        if status.dwCurrentState == state { return Ok(()); }
        ensure!(since.elapsed() < STOPPING, "the service stays in state {}", status.dwCurrentState.0);
        std::thread::sleep(LOOK);
    }
}

fn ended(process: &OwnedHandle) -> Result<u32> {
    let mut code = 0;
    unsafe {
        WaitForSingleObject(HANDLE(process.as_raw_handle()), INFINITE);
        GetExitCodeProcess(HANDLE(process.as_raw_handle()), &mut code)?;
    }
    Ok(code)
}

enum Word { Locked(u32), Stop }

static WORDS: LazyLock<(mpsc::Sender<Word>, parking_lot::Mutex<mpsc::Receiver<Word>>)> = LazyLock::new(|| {
    let (tell, words) = mpsc::channel();
    (tell, parking_lot::Mutex::new(words))
});
static STATUS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS, dwCurrentState: state, dwControlsAccepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SESSIONCHANGE,
        ..Default::default()
    };
    let _ = unsafe { SetServiceStatus(SERVICE_STATUS_HANDLE(STATUS.load(Ordering::SeqCst)), &status) };
}

unsafe extern "system" fn control(what: u32, event: u32, about: *mut c_void, _: *mut c_void) -> u32 {
    match what {
        SERVICE_CONTROL_STOP => _ = WORDS.0.send(Word::Stop),
        SERVICE_CONTROL_SESSIONCHANGE if event == WTS_SESSION_LOCK => {
            let session = unsafe { (*about.cast::<WTSSESSION_NOTIFICATION>()).dwSessionId };
            let _ = WORDS.0.send(Word::Locked(session));
        }
        _ => {}
    }
    NO_ERROR.0
}

unsafe extern "system" fn service(_: u32, _: *mut PWSTR) {
    let Ok(status) = (unsafe { RegisterServiceCtrlHandlerExW(SERVICE, Some(control), None) }) else { return };
    STATUS.store(status.0, Ordering::SeqCst);
    report(SERVICE_RUNNING);
    // It may be locked already. Otherwise this helper ends at once.
    let _ = WORDS.0.send(Word::Locked(unsafe { WTSGetActiveConsoleSessionId() }));
    for word in WORDS.1.lock().iter() {
        match word {
            Word::Locked(session) => _ = std::thread::spawn(move || attend(session)),
            Word::Stop => break,
        }
    }
    report(SERVICE_STOPPED);
}

fn attend(session: u32) {
    for _ in 0..STARTS {
        if matches!(start(session).and_then(|helper| ended(&helper)), Ok(0)) { return; }
        std::thread::sleep(LOCKING);
    }
}

/// Starts this program once more with the service's rights, in the session that is locked.
fn start(session: u32) -> Result<OwnedHandle> {
    let program = std::env::current_exe()?;
    let mut command: Vec<u16> = format!("\"{}\" lock-screen show\0", program.display()).encode_utf16().collect();
    let mut desktop: Vec<u16> = "winsta0\\Default\0".encode_utf16().collect();
    unsafe {
        let (mut own, mut token) = (HANDLE::default(), HANDLE::default());
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)?;
        let _own = OwnedHandle::from_raw_handle(own.0);
        DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityIdentification, TokenPrimary, &mut token)?;
        let _token = OwnedHandle::from_raw_handle(token.0);
        SetTokenInformation(token, TokenSessionId, (&raw const session).cast(), size_of::<u32>() as u32)?;
        let about = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
        let mut started = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            token, &HSTRING::from(program.as_path()), PWSTR(command.as_mut_ptr()), None, None, false, CREATE_NO_WINDOW, None, None, &about, &mut started,
        )?;
        drop(OwnedHandle::from_raw_handle(started.hThread.0));
        Ok(OwnedHandle::from_raw_handle(started.hProcess.0))
    }
}

/// On the lock screen, until it is unlocked.
async fn show() -> Result<()> {
    let since = Instant::now();
    while session_locked() != Some(true) {
        if since.elapsed() >= LOCKING { return Ok(()); }
        tokio::time::sleep(LOOK).await;
    }
    follow_desktops();
    let session = session()?;
    let user = unsafe {
        let mut token = HANDLE::default();
        WTSQueryUserToken(session, &mut token)?;
        crate::phone::pc::user_of(&OwnedHandle::from_raw_handle(token.0))?
    };
    let rules = HSTRING::from(format!("D:P(A;;GA;;;SY)(A;;{PIPE_RIGHTS:#x};;;{user})"));
    let unlocked = async { while session_locked() == Some(true) { tokio::time::sleep(LOOK).await; } };
    let listening = async {
        let mut first = true;
        loop {
            let server = unsafe {
                let mut descriptor = PSECURITY_DESCRIPTOR::default();
                ConvertStringSecurityDescriptorToSecurityDescriptorW(&rules, SDDL_REVISION_1, &mut descriptor, None)?;
                let mut security = SECURITY_ATTRIBUTES {
                    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: descriptor.0, bInheritHandle: false.into(),
                };
                let server = ServerOptions::new().first_pipe_instance(first).max_instances(PHONES)
                    .create_with_security_attributes_raw(pipe(session), (&raw mut security).cast());
                LocalFree(HLOCAL(descriptor.0));
                server
            };
            let server = match server {
                // Another helper has it: Windows said twice that it was locked.
                Err(e) if first && e.kind() == std::io::ErrorKind::PermissionDenied => return Ok(()),
                // As many phones as there may be.
                Err(_) if !first => { tokio::time::sleep(LOCKING).await; continue; }
                server => server?,
            };
            first = false;
            server.connect().await?;
            tokio::spawn(serve(server, Arc::new(ThisMac), || session_locked() != Some(true)));
        }
    };
    tokio::select! { () = unlocked => Ok(()), end = listening => end }
}
