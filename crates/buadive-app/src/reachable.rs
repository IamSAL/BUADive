//! Keeps this Mac reachable while its user is away, and warns about what would cut them off.
use anyhow::Result;
use buadive_core::AppConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub ok: bool,
    pub text: String,
}

/// Starts or stops keeping the Mac awake. Call at launch and after every settings change.
pub fn apply(_config: &AppConfig) {}

/// `None` turns it off. Asks for the administrator password, so call it off the main thread.
pub fn set_daily_wake(_time: Option<&str>) -> Result<()> {
    Ok(())
}

/// What could cut the user off, worst first. Runs commands, so call it off the main thread.
pub fn checks(_config: &AppConfig) -> Vec<Check> {
    Vec::new()
}
