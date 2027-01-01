//! A phone can't control a Linux computer yet.
use super::{Camera, Desk, Display, Event, Point, Tell, View};
use anyhow::{Result, bail};
use std::time::Duration;

#[derive(Default)]
pub struct RealDesk;

impl Desk for RealDesk {
    fn post(&mut self, _: Event) {}
    fn cursor(&self) -> Option<Point> { None }
    fn displays(&self) -> Vec<Display> { displays() }
}

pub fn clock() -> i64 { 0 }
pub fn displays() -> Vec<Display> { Vec::new() }
pub fn locked() -> bool { false }
pub fn unused() -> Duration { Duration::ZERO }

pub fn watch(_: &View, _: u32, _: Tell) -> Result<Box<dyn Camera>> {
    bail!("A phone can't show a Linux screen yet")
}
