//! The phone's mouse and keyboard on this PC.
use crate::remote::{Desk, Display, Event, Point};

/// This PC itself.
pub struct RealDesk;

impl Desk for RealDesk {
    /// Not made yet.
    fn post(&mut self, _: Event) {}

    fn cursor(&self) -> Option<Point> {
        crate::input::cursor_pos().map(|(x, y)| (x.into(), y.into()))
    }

    fn displays(&self) -> Vec<Display> {
        crate::remote::displays()
    }
}
