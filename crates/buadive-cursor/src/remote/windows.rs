//! The PC's displays, whether it is locked, and how long nobody used it.
use super::Display;
use std::time::Duration;

mod capture;
mod encode;
mod hands;

pub use capture::{clock, watch};
pub use hands::RealDesk;

/// Not made yet.
pub fn displays() -> Vec<Display> {
    Vec::new()
}

/// Since the last input from anyone at the PC, a phone or a program. Not made yet.
pub fn unused() -> Duration {
    Duration::ZERO
}

/// Not made yet, and nothing may be shown until it is.
pub fn locked() -> bool {
    true
}
