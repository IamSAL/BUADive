//! How much picture may be on its way to the phone, judged by when the phone says it has shown it.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const START: f64 = 4e6;
const LEAST: f64 = 0.6e6;
const MOST: f64 = 12e6;
const FRAME: Duration = Duration::from_micros(16_667);
/// How long the shortest delay counts as the connection's own.
const MEMORY: Duration = Duration::from_secs(10);
/// Waiting time on top of that delay: below the first the bitrate may rise, above the second it has to fall.
const CLEAR: Duration = Duration::from_millis(25);
const QUEUE: Duration = Duration::from_millis(60);
const LOST: Duration = Duration::from_secs(3);

struct Sent { n: u32, at: Instant, bytes: usize }
struct Shown { at: Instant, delay: Duration, bytes: usize }

pub struct Flow {
    rate: f64,
    sent: VecDeque<Sent>,
    shown: VecDeque<Shown>,
    cut: Instant,
}

impl Flow {
    pub fn new(now: Instant) -> Self {
        Self { rate: START, sent: VecDeque::new(), shown: VecDeque::new(), cut: now }
    }

    /// Bits a second.
    pub fn rate(&self) -> u32 {
        self.rate as u32
    }

    /// The connection's own delay, without waiting.
    fn base(&self) -> Option<Duration> {
        self.shown.iter().map(|s| s.delay).min()
    }

    /// About one round trip and two pictures may be on the way, in number and in bytes.
    pub fn room(&self) -> bool {
        let Some(base) = self.base() else { return self.sent.is_empty() };
        let time = base + FRAME * 2;
        let bytes: usize = self.sent.iter().map(|s| s.bytes).sum();
        self.sent.len() < time.div_duration_f64(FRAME).ceil() as usize && (bytes as f64) < self.rate / 8. * time.as_secs_f64()
    }

    pub fn sent(&mut self, n: u32, bytes: usize, now: Instant) {
        self.sent.push_back(Sent { n, at: now, bytes });
    }

    /// Shown pictures come in order, so everything before this one is done too.
    pub fn acked(&mut self, n: u32, now: Instant) {
        let mut bytes = 0;
        let mut last = None;
        while let Some(sent) = self.sent.pop_front_if(|s| s.n <= n) {
            bytes += sent.bytes;
            last = Some(sent);
        }
        // One that was shown before, or never sent.
        let Some(last) = last.filter(|s| s.n == n) else { return };
        let since = self.shown.back().map_or(FRAME, |s| now - s.at).min(Duration::from_millis(100));
        self.shown.push_back(Shown { at: now, delay: now - last.at, bytes });
        while self.shown.pop_front_if(|s| now - s.at > MEMORY).is_some() {}

        let base = self.base().unwrap_or_default();
        let recent = base.max(Duration::from_millis(200));
        // One late picture is bad luck. When even the quickest was late, they wait for each other.
        let waited = self.shown.iter().filter(|s| now - s.at <= recent).map(|s| s.delay).min().unwrap_or_default() - base;
        if waited > QUEUE && now - self.cut > recent + base {
            self.cut = now;
            self.rate = (self.rate * 0.75).max(LEAST);
        } else if waited < CLEAR {
            // What isn't used says nothing about what would fit.
            let used: usize = self.shown.iter().filter(|s| now - s.at <= Duration::from_secs(1)).map(|s| s.bytes).sum();
            if used as f64 * 8. > self.rate / 2. { self.rate = (self.rate * (1. + 0.4 * since.as_secs_f64())).min(MOST); }
        }
    }

    /// The phone hasn't shown anything for so long that what is on the way can't be counted on.
    pub fn lost(&self, now: Instant) -> bool {
        self.sent.front().is_some_and(|s| now - s.at > LOST)
    }

    /// Starts over with what is on the way, at half the rate when it was lost.
    pub fn forget(&mut self, lost: bool) {
        self.sent.clear();
        if lost { self.rate = (self.rate / 2.).max(LEAST); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection that carries `bits` a second in order and takes `trip` there and back.
    struct Line { bits: f64, trip: Duration, free: Instant }

    /// Sends pictures as fast as `Flow` allows. `size` gives the bytes of one at a bitrate.
    /// Returns the longest time to the phone and back in the second half, and pictures a second.
    fn play(flow: &mut Flow, line: &mut Line, start: &mut Instant, seconds: u32, size: impl Fn(u32, u32) -> usize) -> (Duration, f64) {
        let (mut n, mut acks) = (0, VecDeque::<(Instant, u32, Duration)>::new());
        let (mut worst, mut count) = (Duration::ZERO, 0);
        let first = flow.sent.back().map_or(0, |s| s.n) + 1_000_000;
        let ticks = seconds * 1000;
        for ms in 0..ticks {
            let now = *start + Duration::from_millis(ms.into());
            while let Some((_, n, took)) = acks.pop_front_if(|a| a.0 <= now) {
                flow.acked(n, now);
                if ms > ticks / 2 { worst = worst.max(took); count += 1; }
            }
            if ms % 17 == 0 && flow.room() {
                let bytes = size(n, flow.rate());
                line.free = line.free.max(now) + Duration::from_secs_f64(bytes as f64 * 8. / line.bits);
                // Some acks come late, as over Wi-Fi.
                let late = Duration::from_millis(u64::from(n * 7919 % 40));
                let back = (line.free + line.trip + late).max(acks.back().map_or(now, |a| a.0));
                acks.push_back((back, first + n, back - now));
                flow.sent(first + n, bytes, now);
                n += 1;
            }
        }
        *start += Duration::from_millis(ticks.into());
        for (_, n, _) in acks { flow.acked(n, *start); }
        (worst, f64::from(count) / f64::from(seconds) * 2.)
    }

    /// As the encoder does: near its share of the bitrate, with a floor.
    fn video(_: u32, rate: u32) -> usize {
        (rate as usize / 8 / 60).max(6000)
    }

    #[test]
    fn a_good_connection_gets_every_picture_and_the_highest_bitrate() {
        for trip in [70, 100, 130] {
            let mut now = Instant::now();
            let mut flow = Flow::new(now);
            let mut line = Line { bits: 40e6, trip: Duration::from_millis(trip), free: now };
            let (worst, fps) = play(&mut flow, &mut line, &mut now, 20, video);
            assert_eq!(flow.rate(), 12_000_000, "{trip} ms");
            assert!(fps > 50., "{trip} ms: {fps} a second");
            assert!(worst < Duration::from_millis(trip + 60), "{trip} ms: {worst:?}");
        }
    }

    #[test]
    fn a_slow_connection_never_fills_up() {
        for (bits, least) in [(8e6, 40.), (4e6, 30.), (1.5e6, 12.)] {
            let mut now = Instant::now();
            let mut flow = Flow::new(now);
            let mut line = Line { bits, trip: Duration::from_millis(100), free: now };
            let (worst, fps) = play(&mut flow, &mut line, &mut now, 20, video);
            assert!(worst < Duration::from_millis(350), "{bits}: {worst:?}");
            assert!(f64::from(flow.rate()) < bits * 1.35 && fps > least, "{bits}: {} and {fps} a second", flow.rate());
        }
    }

    #[test]
    fn it_follows_a_connection_that_gets_worse_and_better() {
        let mut now = Instant::now();
        let mut flow = Flow::new(now);
        let mut line = Line { bits: 40e6, trip: Duration::from_millis(80), free: now };
        play(&mut flow, &mut line, &mut now, 20, video);
        line.bits = 2e6;
        let (worst, _) = play(&mut flow, &mut line, &mut now, 12, video);
        assert!(flow.rate() < 2_700_000 && worst < Duration::from_millis(350), "{} {worst:?}", flow.rate());
        line.bits = 40e6;
        play(&mut flow, &mut line, &mut now, 20, video);
        assert!(flow.rate() > 11_000_000, "{}", flow.rate());
    }

    #[test]
    fn a_still_screen_proves_nothing() {
        let mut now = Instant::now();
        let mut flow = Flow::new(now);
        let mut line = Line { bits: 40e6, trip: Duration::from_millis(80), free: now };
        play(&mut flow, &mut line, &mut now, 20, |_, _| 500);
        assert_eq!(flow.rate(), START as u32);
    }

    #[test]
    fn only_one_picture_goes_before_the_first_answer_and_few_after() {
        let now = Instant::now();
        let mut flow = Flow::new(now);
        assert!(flow.room());
        flow.sent(1, 80_000, now);
        assert!(!flow.room());
        flow.acked(9, now);
        assert!(flow.room(), "a later one means this one is done");
        flow.sent(2, 80_000, now);
        flow.acked(2, now + Duration::from_millis(100));
        let mut count = 0;
        while flow.room() { count += 1; flow.sent(2 + count, 10, now); }
        assert_eq!(count, 8, "100 ms and two more");
        flow.acked(1, now + Duration::from_secs(1));
        assert!(!flow.room());

        assert!(!flow.lost(now + LOST) && flow.lost(now + LOST + FRAME));
        flow.forget(true);
        assert!(flow.room() && !flow.lost(now + LOST * 2) && flow.rate() == 2_000_000);
        for _ in 0..5 { flow.forget(true); }
        assert_eq!(flow.rate(), 600_000);
    }
}
