//! A locked file next to the settings marks the running copy. Finder and the Dock already reopen a
//! running app, so this covers a second copy of the app and launches from Terminal.
use objc2::{AnyThread, DefinedClass, define_class, msg_send, rc::Retained, sel};
use objc2_app_kit::NSApplicationWillTerminateNotification;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObject};
use parking_lot::Mutex;
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::Read,
    path::{Path, PathBuf},
};

/// Left in the lock file by a copy that ended on purpose.
const QUIT: &str = "quit";

/// Held by the running copy. The system drops the lock with the process, so a crash never blocks
/// the next launch.
pub struct Instance {
    lock: Mutex<Option<File>>,
    path: PathBuf,
    request: PathBuf,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and nothing here implements Drop.
    #[unsafe(super(NSObject))]
    #[ivars = PathBuf]
    struct QuitObserver;

    impl QuitObserver {
        #[unsafe(method(quitting:))]
        fn quitting(&self, _: &NSNotification) {
            let _ = std::fs::write(self.ivars(), QUIT);
        }
    }
);

/// Quitting from the menu or the Dock ends the process inside AppKit, so `release` never runs.
fn mark_quit_from_menu(path: &Path) {
    let observer = QuitObserver::alloc().set_ivars(path.to_owned());
    let observer: Retained<QuitObserver> = unsafe { msg_send![super(observer), init] };
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &observer, sel!(quitting:), Some(NSApplicationWillTerminateNotification), None);
    }
    // The notification center does not keep it alive.
    std::mem::forget(observer);
}

fn beside(config: &Path, suffix: &str) -> PathBuf {
    let mut path = config.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

/// Returns `None` after asking the copy that already runs to show its window. The login job waits
/// for that copy instead, and returns its place only if it crashes.
pub fn claim(config: &Path) -> Option<Instance> {
    let login_job = crate::startup::is_login_job();
    // Turned off while this job ran: launchd still knows it until logout.
    if login_job && !crate::startup::is_launch_at_startup_enabled() { return None; }
    let (path, request) = (beside(config, ".lock"), beside(config, ".open"));
    let file = config
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| File::create(&path));
    let lock = match file.map(|file| (file.try_lock(), file)) {
        Ok((Ok(()), file)) => {
            let _ = std::fs::remove_file(&request);
            Some(file)
        }
        Ok((Err(TryLockError::WouldBlock), _)) if login_job => return take_over(config),
        Ok((Err(TryLockError::WouldBlock), _)) => {
            if let Err(e) = File::create(&request) {
                tracing::warn!("Could not reach the running copy: {e}");
            }
            return None;
        }
        // Starting twice is better than not starting.
        Ok((Err(TryLockError::Error(e)), _)) | Err(e) => {
            tracing::warn!("Could not check for a running copy: {e}");
            None
        }
    };
    mark_quit_from_menu(&path);
    Some(Instance { lock: Mutex::new(lock), path, request })
}

/// Waits for the running copy to end. Returns its place if it crashed and `None` if it quit.
pub(super) fn take_over(config: &Path) -> Option<Instance> {
    let (path, request) = (beside(config, ".lock"), beside(config, ".open"));
    let mut file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
    file.lock().ok()?;
    let mut last = String::new();
    file.read_to_string(&mut last).ok()?;
    if last == QUIT { return None; }
    mark_quit_from_menu(&path);
    Some(Instance { lock: Mutex::new(Some(file)), path, request })
}

impl Instance {
    /// Whether another launch asked for the window since the last call.
    pub fn open_requested(&self) -> bool {
        self.lock.lock().is_some() && std::fs::remove_file(&self.request).is_ok()
    }

    /// Lets the next launch start normally. Call before restarting for an update.
    pub fn release(&self) {
        let mut lock = self.lock.lock();
        if lock.is_some() { let _ = std::fs::write(&self.path, QUIT); }
        lock.take();
    }
}

#[test]
fn login_job_takes_over_after_a_crash_but_not_after_quitting() {
    let config = std::env::temp_dir().join(format!("bua-takeover-{}", std::process::id()));
    let wait = || {
        let config = config.clone();
        let waiting = std::thread::spawn(move || take_over(&config));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!waiting.is_finished(), "one copy at a time");
        waiting
    };

    let running = claim(&config).unwrap();
    let waiting = wait();
    drop(running);
    let running = waiting.join().unwrap().expect("a crash is followed by a new copy");
    assert!(claim(&config).is_none() && running.open_requested());

    let waiting = wait();
    running.release();
    assert!(waiting.join().unwrap().is_none(), "Quit in the notch menu");

    let running = claim(&config).expect("the app still opens after quitting");
    let waiting = wait();
    unsafe {
        NSNotificationCenter::defaultCenter().postNotificationName_object(NSApplicationWillTerminateNotification, None);
    }
    drop(running);
    assert!(waiting.join().unwrap().is_none(), "Quit in the menu bar or the Dock");
}
