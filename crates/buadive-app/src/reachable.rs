//! Keeps this Mac reachable while its user is away, and warns about what would cut them off.
#[cfg(target_os = "macos")]
#[path = "reachable/macos.rs"]
mod platform;
#[cfg(target_os = "macos")]
pub use platform::{allow_closed_lid, apply, checks, set_daily_wake};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub ok: bool,
    pub text: String,
}

#[cfg(windows)]
mod platform {
    use super::Check;
    use buadive_core::AppConfig;

    pub fn apply(_config: &AppConfig) {}

    pub fn allow_closed_lid() -> anyhow::Result<()> {
        anyhow::bail!("This works on a Mac only.")
    }

    pub fn set_daily_wake(_time: Option<&str>) -> anyhow::Result<()> {
        anyhow::bail!("This works on a Mac only.")
    }

    pub fn checks(_config: &AppConfig) -> Vec<Check> {
        Vec::new()
    }
}
#[cfg(windows)]
pub use platform::{allow_closed_lid, apply, checks, set_daily_wake};
