//! Control while the PC is locked. Windows shows its lock screen where only its own programs can see or click,
//! so a helper with those rights does both, and this carries the picture and the keys to it and back.
//!
//! The helper knows nothing about phones. Dive decides which of them may use it, as for the unlocked PC.
use super::control::{Mac, ThisMac};
use anyhow::{Context, Result, bail, ensure};
use buadive_cursor::remote::{Ask, Camera, Desk, Display, Event, Flags, Picture, Point, Shot, Tell, View};
use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::helper;
#[cfg(windows)]
pub use windows::{change, installed, ready, run};

const LOOK: Duration = Duration::from_millis(33);
const START_TIME: Duration = Duration::from_secs(20);
/// The desktop with the user's windows comes a moment after the lock has gone.
const UNLOCKING: Duration = Duration::from_secs(4);
const MAX_MESSAGE: u32 = 32 << 20;

#[derive(Debug, Serialize, Deserialize)]
enum Order {
    Watch { n: u32, view: View, rate: u32 },
    Take { n: u32, ask: Ask },
    Stop { n: u32 },
    Post(Event),
    Leaving(Flags),
}

/// `n` is the number of the watch it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum News {
    Desk { displays: Vec<Display>, cursor: Option<Point> },
    Watching { n: u32, problem: Option<String> },
    Changed { n: u32 },
    /// Its data follows as a message of its own.
    Picture { n: u32, key: bool, at: u64 },
    NoPicture { n: u32 },
    Stopped { n: u32 },
}

async fn write(to: &mut (impl AsyncWrite + Unpin), data: &[u8]) -> Result<()> {
    to.write_u32(data.len().try_into()?).await?;
    to.write_all(data).await?;
    Ok(to.flush().await?)
}

async fn read(from: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>> {
    let size = from.read_u32().await?;
    ensure!(size <= MAX_MESSAGE, "a message of {size} bytes");
    let mut data = vec![0; size as usize];
    from.read_exact(&mut data).await?;
    Ok(data)
}

async fn hear<T: DeserializeOwned>(from: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    Ok(serde_json::from_slice(&read(from).await?)?)
}

// ---- the helper's side ----

/// Does what Dive says until Dive leaves or `mac` is no longer for the helper to show.
async fn serve(line: impl AsyncRead + AsyncWrite, mac: Arc<dyn Mac>, over: impl Fn() -> bool) -> Result<()> {
    let (mut from, mut to) = tokio::io::split(line);
    let (tell, mut news) = unbounded_channel::<(News, Vec<u8>)>();
    let (order, mut orders) = unbounded_channel::<Order>();
    let writing = async {
        while let Some((news, data)) = news.recv().await {
            write(&mut to, &serde_json::to_vec(&news)?).await?;
            if matches!(news, News::Picture { .. }) { write(&mut to, &data).await?; }
        }
        anyhow::Ok(())
    };
    // A message that has begun has to be read to its end, so this is never broken off for something else.
    let reading = async {
        loop { if order.send(hear(&mut from).await?).is_err() { return anyhow::Ok(()); } }
    };
    let working = async {
        let mut desk = mac.desk();
        let mut camera: Option<(u32, Box<dyn Camera>)> = None;
        let mut last = None;
        let mut look = tokio::time::interval(LOOK);
        look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = look.tick() => {
                    if over() { return; }
                    let now = News::Desk { displays: desk.displays(), cursor: desk.cursor() };
                    if last.as_ref() != Some(&now) {
                        let _ = tell.send((now.clone(), Vec::new()));
                        last = Some(now);
                    }
                }
                Some(order) = orders.recv() => {
                    // What was on its way when the PC was unlocked must not reach the user's windows.
                    if over() { return; }
                    match order {
                        Order::Watch { n, view, rate } => {
                            // Windows lets a display be captured only once.
                            drop(camera.take());
                            let (mac, shots) = (Arc::clone(&mac), tell.clone());
                            let started = tokio::task::spawn_blocking(move || mac.watch(&view, rate, Arc::new(move |shot| {
                                let (news, data) = match shot {
                                    Shot::Changed => (News::Changed { n }, Vec::new()),
                                    Shot::Picture(Some(picture)) => (News::Picture { n, key: picture.key, at: picture.at }, picture.data),
                                    Shot::Picture(None) => (News::NoPicture { n }, Vec::new()),
                                    Shot::Stopped { .. } => (News::Stopped { n }, Vec::new()),
                                };
                                let _ = shots.send((news, data));
                            }))).await.context("the capture crashed").flatten();
                            let problem = started.as_ref().err().map(|e| format!("{e:#}"));
                            camera = started.ok().map(|new| (n, new));
                            let _ = tell.send((News::Watching { n, problem }, Vec::new()));
                        }
                        Order::Take { n, ask } => if let Some((_, camera)) = camera.as_mut().filter(|(own, _)| *own == n) {
                            // Dive waits for an answer. What it heard about may already be in the picture before.
                            if !camera.take(ask) && !camera.take(Ask { again: true, ..ask }) { let _ = tell.send((News::NoPicture { n }, Vec::new())); }
                        },
                        Order::Stop { n } => { camera.take_if(|(own, _)| *own == n); }
                        Order::Post(event) => desk.post(event),
                        Order::Leaving(held) => desk.leaving(held),
                    }
                }
            }
        }
    };
    tokio::select! { end = writing => end, end = reading => end, () = working => Ok(()) }
}

// ---- Dive's side ----

/// The locked screen, as a phone's session sees it.
pub(super) struct LockScreen {
    orders: UnboundedSender<Order>,
    shared: Arc<Shared>,
    number: AtomicU32,
}

#[derive(Default)]
struct Shared {
    /// The helper has gone: the PC was unlocked.
    over: AtomicBool,
    desk: Mutex<(Vec<Display>, Option<Point>)>,
    watch: Mutex<Option<Watch>>,
}

struct Watch {
    n: u32,
    tell: Tell,
    started: Option<mpsc::Sender<Result<()>>>,
    fresh: bool,
    any: bool,
}

impl Shared {
    fn hear(&self, news: News, data: Vec<u8>) {
        let n = match news {
            News::Desk { displays, cursor } => return *self.desk.lock() = (displays, cursor),
            News::Watching { n, .. } | News::Changed { n } | News::Picture { n, .. } | News::NoPicture { n } | News::Stopped { n } => n,
        };
        let (tell, shot) = {
            let mut watch = self.watch.lock();
            let Some(watch) = watch.as_mut().filter(|watch| watch.n == n) else { return };
            let shot = match news {
                News::Watching { problem, .. } => {
                    if let Some(started) = watch.started.take() { let _ = started.send(problem.map_or(Ok(()), |problem| Err(anyhow::anyhow!(problem)))); }
                    return;
                }
                News::Changed { .. } => {
                    (watch.fresh, watch.any) = (true, true);
                    Shot::Changed
                }
                News::Picture { key, at, .. } => Shot::Picture(Some(Picture { key, at, data })),
                News::NoPicture { .. } => Shot::Picture(None),
                _ => Shot::Stopped { by_user: false },
            };
            (Arc::clone(&watch.tell), shot)
        };
        tell(shot);
    }
}

impl LockScreen {
    /// Returns when the helper has said what there is to see.
    async fn open(line: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self> {
        let (mut from, mut to) = tokio::io::split(line);
        let first = hear(&mut from).await?;
        let News::Desk { .. } = first else { bail!("the helper began with {first:?}") };
        let shared = Arc::<Shared>::default();
        shared.hear(first, Vec::new());
        let (orders, mut waiting) = unbounded_channel::<Order>();
        let heard = Arc::clone(&shared);
        tokio::spawn(async move {
            let writing = async {
                while let Some(order) = waiting.recv().await { write(&mut to, &serde_json::to_vec(&order)?).await?; }
                anyhow::Ok(())
            };
            let reading = async {
                loop {
                    let news = hear(&mut from).await?;
                    let data = if matches!(news, News::Picture { .. }) { read(&mut from).await? } else { Vec::new() };
                    heard.hear(news, data);
                }
            };
            let end: Result<()> = tokio::select! { end = writing => end, end = reading => end };
            tracing::debug!("The lock screen's helper left: {end:?}");
            heard.over.store(true, Ordering::SeqCst);
            drop(waiting);
            // Whoever waits for a start hears that it won't come.
            heard.watch.lock().take();
        });
        Ok(Self { orders, shared, number: AtomicU32::new(0) })
    }
}

impl Mac for LockScreen {
    /// For a session this means that it can't go on here.
    fn locked(&self) -> bool { self.shared.over.load(Ordering::SeqCst) }
    fn unused(&self) -> Duration { Duration::ZERO }
    fn may_record(&self) -> bool { true }
    fn may_control(&self) -> bool { true }
    /// A question of Dive's is behind the lock screen.
    fn asking(&self) -> Option<Duration> { None }

    fn desk(&self) -> Box<dyn Desk> {
        Box::new(FarDesk { orders: self.orders.clone(), shared: Arc::clone(&self.shared) })
    }

    fn watch(&self, view: &View, rate: u32, tell: Tell) -> Result<Box<dyn Camera>> {
        let n = self.number.fetch_add(1, Ordering::Relaxed);
        let (started, answer) = mpsc::channel();
        *self.shared.watch.lock() = Some(Watch { n, tell, started: Some(started), fresh: false, any: false });
        self.orders.send(Order::Watch { n, view: view.clone(), rate }).ok().context("the PC was unlocked")?;
        answer.recv_timeout(START_TIME).context("the lock screen's helper didn't answer")??;
        Ok(Box::new(FarCamera { n, orders: self.orders.clone(), shared: Arc::clone(&self.shared) }))
    }

    fn successor(&self) -> BoxFuture<'static, Option<Arc<dyn Mac>>> {
        Box::pin(async {
            let since = Instant::now();
            while ThisMac.locked() {
                if since.elapsed() >= UNLOCKING { return None; }
                tokio::time::sleep(LOOK).await;
            }
            Some(Arc::new(ThisMac) as Arc<dyn Mac>)
        })
    }
}

struct FarDesk { orders: UnboundedSender<Order>, shared: Arc<Shared> }

impl Desk for FarDesk {
    fn post(&mut self, event: Event) { let _ = self.orders.send(Order::Post(event)); }
    fn leaving(&mut self, held: Flags) { let _ = self.orders.send(Order::Leaving(held)); }
    fn cursor(&self) -> Option<Point> { self.shared.desk.lock().1 }
    fn displays(&self) -> Vec<Display> { self.shared.desk.lock().0.clone() }
}

struct FarCamera { n: u32, orders: UnboundedSender<Order>, shared: Arc<Shared> }

impl Camera for FarCamera {
    fn take(&mut self, ask: Ask) -> bool {
        {
            let mut watch = self.shared.watch.lock();
            let Some(watch) = watch.as_mut().filter(|watch| watch.n == self.n && watch.any) else { return false };
            if !std::mem::take(&mut watch.fresh) && !ask.again { return false; }
        }
        self.orders.send(Order::Take { n: self.n, ask }).is_ok()
    }
}

impl Drop for FarCamera {
    fn drop(&mut self) { let _ = self.orders.send(Order::Stop { n: self.n }); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buadive_cursor::remote::Part;

    #[derive(Default)]
    struct Pc { posted: Mutex<Vec<Event>>, tell: Mutex<Option<Tell>>, broken: bool }
    struct FakePc(Arc<Pc>);
    struct FakeDesk(Arc<Pc>);
    struct FakeCamera { tell: Tell, fresh: bool }

    fn display() -> Display { Display { id: 1, main: true, x: 0., y: 0., w: 1920., h: 1080., scale: 1. } }

    impl Desk for FakeDesk {
        fn post(&mut self, event: Event) { self.0.posted.lock().push(event); }
        fn cursor(&self) -> Option<Point> { Some((3., 4.)) }
        fn displays(&self) -> Vec<Display> { vec![display()] }
    }

    impl Camera for FakeCamera {
        fn take(&mut self, ask: Ask) -> bool {
            if !std::mem::take(&mut self.fresh) && !ask.again { return false; }
            (self.tell)(Shot::Picture(Some(Picture { key: ask.key, at: 7, data: vec![9; 100_000] })));
            true
        }
    }

    impl Mac for FakePc {
        fn locked(&self) -> bool { false }
        fn unused(&self) -> Duration { Duration::ZERO }
        fn may_record(&self) -> bool { true }
        fn may_control(&self) -> bool { true }
        fn asking(&self) -> Option<Duration> { None }
        fn desk(&self) -> Box<dyn Desk> { Box::new(FakeDesk(Arc::clone(&self.0))) }
        fn watch(&self, _: &View, _: u32, tell: Tell) -> Result<Box<dyn Camera>> {
            ensure!(!self.0.broken, "no graphics card");
            tell(Shot::Changed);
            // The second one is known here before Dive has asked for the first.
            tell(Shot::Changed);
            *self.0.tell.lock() = Some(Arc::clone(&tell));
            Ok(Box::new(FakeCamera { tell, fresh: true }))
        }
    }

    fn view() -> View {
        View { monitor: Some(1), w: 1920, h: 1080, x: 0., y: 0., pw: 1920., ph: 1080., parts: vec![Part { display: 1, x: 0, y: 0, w: 1920, h: 1080 }] }
    }

    async fn pair(pc: Arc<Pc>) -> (Arc<LockScreen>, Arc<AtomicBool>, tokio::task::JoinHandle<Result<()>>) {
        let (near, far) = tokio::io::duplex(4096);
        let unlocked = Arc::new(AtomicBool::new(false));
        let over = Arc::clone(&unlocked);
        let helper = tokio::spawn(serve(far, Arc::new(FakePc(pc)), move || over.load(Ordering::SeqCst)));
        (Arc::new(LockScreen::open(near).await.unwrap()), unlocked, helper)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_picture_comes_and_keys_go_until_the_pc_is_unlocked() {
        let pc = Arc::<Pc>::default();
        let (screen, unlocked, helper) = pair(Arc::clone(&pc)).await;
        let mut desk = screen.desk();
        assert_eq!((desk.displays(), desk.cursor()), (vec![display()], Some((3., 4.))));

        let (tx, mut shots) = unbounded_channel();
        let own = Arc::clone(&screen);
        let mut camera = tokio::task::spawn_blocking(move || own.watch(&view(), 1000, Arc::new(move |shot| { let _ = tx.send(shot); }))).await.unwrap().unwrap();
        assert_eq!((shots.recv().await, shots.recv().await), (Some(Shot::Changed), Some(Shot::Changed)));
        let ask = Ask { key: true, again: false, rate: 1000 };
        assert!(camera.take(ask));
        assert_eq!(shots.recv().await, Some(Shot::Picture(Some(Picture { key: true, at: 7, data: vec![9; 100_000] }))));
        assert!(!camera.take(ask), "nothing new");
        let tell = pc.tell.lock().clone().unwrap();
        tell(Shot::Changed);
        assert_eq!(shots.recv().await, Some(Shot::Changed));
        assert!(camera.take(ask));
        assert!(matches!(shots.recv().await, Some(Shot::Picture(Some(_)))), "the helper has shown that change already, and still answers");

        let key = |code| Event::Key { code, down: true, repeat: false, flags: Flags::SHIFT };
        desk.post(key(65));
        desk.post(Event::Text("pässword".into()));
        while pc.posted.lock().len() < 2 { tokio::task::yield_now().await; }
        assert_eq!(*pc.posted.lock(), [key(65), Event::Text("pässword".into())]);

        unlocked.store(true, Ordering::SeqCst);
        desk.post(key(66));
        helper.await.unwrap().unwrap();
        assert_eq!(pc.posted.lock().len(), 2, "nothing reaches the unlocked PC");
        while !screen.locked() { tokio::task::yield_now().await; }
        assert!(tokio::task::spawn_blocking(move || screen.watch(&view(), 1, Arc::new(|_| {})).is_err()).await.unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_screen_that_cannot_be_shown_says_why() {
        let (screen, ..) = pair(Arc::new(Pc { broken: true, ..Default::default() })).await;
        let why = tokio::task::spawn_blocking(move || screen.watch(&view(), 1, Arc::new(|_| {})).err().unwrap()).await.unwrap();
        assert_eq!(why.to_string(), "no graphics card");
    }

    #[tokio::test]
    async fn nonsense_from_dive_ends_the_line() {
        let (mut near, far) = tokio::io::duplex(4096);
        let helper = tokio::spawn(serve(far, Arc::new(FakePc(Arc::default())), || false));
        near.write_u32(MAX_MESSAGE + 1).await.unwrap();
        assert!(helper.await.unwrap().is_err());
    }
}
