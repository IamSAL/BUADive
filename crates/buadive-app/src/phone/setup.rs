//! What the Phone tab of Dive's window shows and does. The window polls [`status`].
use super::pair::Access;
use buadive_core::AppConfig;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Tailscale is not installed.
    NoTailscale,
    /// Tailscale is installed but not running or signed out.
    TailscaleOff,
    /// Same Wi-Fi was chosen but the user has not accepted the risk yet.
    WifiNotAgreed,
    /// This Mac left the network the user agreed to.
    OtherNetwork,
    NoNetwork,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub url: String,
    pub left: Duration,
}

/// A phone that waits for an answer on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asking {
    pub id: String,
    pub name: String,
    pub number: u8,
    /// The address of the other computer whose page it used to ask.
    pub page: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Milliseconds since 1970, like `last_used`.
    pub added: i64,
    pub last_used: Option<i64>,
    /// It may use the mouse and keyboard.
    pub control: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub problem: Option<Problem>,
    pub code: Option<Code>,
    pub asking: Option<Asking>,
    pub devices: Vec<Device>,
}

/// Whether the user wants this Mac unlocked while a phone is connected.
#[cfg(target_os = "macos")]
pub fn stay_unlocked(wanted: bool) {
    ACCESS.stay_unlocked(wanted);
}

/// Whether the user wants that and a phone is connected, or was until a moment ago.
#[cfg(target_os = "macos")]
pub fn stays_unlocked() -> bool {
    ACCESS.stays_unlocked()
}

pub(super) static ACCESS: LazyLock<Arc<Access>> = LazyLock::new(|| {
    Arc::new(Access::load(AppConfig::config_path().parent().expect("the settings file has a folder")))
});

/// Cheap enough for every frame. Codes only exist while this is being called and nothing is wrong.
pub fn status() -> Status {
    ACCESS.status()
}

/// Whether a phone asks, which may also happen without a code. Unlike [`status`] it keeps no code alive.
pub fn asking() -> bool {
    ACCESS.asking()
}

pub fn answer(id: &str, allow: bool) {
    ACCESS.answer(id, allow);
}

pub fn remove(id: &str) {
    ACCESS.remove(id);
}

/// Takes effect at once, also for a phone that is controlling.
pub fn set_control(id: &str, on: bool) {
    ACCESS.set_control(id, on);
}

/// Identifies the network this Mac is on now, for `phone_wifi_network`. `None` without one.
pub fn current_network() -> Option<String> {
    super::net::network().map(|n| n.id)
}
