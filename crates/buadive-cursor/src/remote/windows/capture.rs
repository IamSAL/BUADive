//! The screen as it changes, through Windows' desktop duplication.
//!
//! Every display that is watched has one thread, which all phones share: Windows lets a program
//! duplicate a display only once. It halves pictures on the display's own graphics card and does the
//! rest itself. Every camera has a thread too, which puts its displays together and encodes them.
use super::encode::Encoder;
use crate::remote::nv12::{Nv12, Pixels, halvings};
use crate::remote::{Ask, Camera, Part, Picture, Shot, Tell, Unable, View, displays};
use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock, Weak, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_ROTATE90, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{Error, Interface};

/// Encoders that fail take their time, and there can be several.
const START_TIME: Duration = Duration::from_secs(15);
/// Not more than about 60 pictures a second, also of displays that show more.
const FRAME: Duration = Duration::from_millis(15);
/// How long to wait for a change before looking at what else there is to do, in milliseconds.
const LOOK: u32 = 10;
/// The first picture can be empty. When no better one follows by then, it wasn't.
const DOUBT: Duration = Duration::from_millis(250);
/// Another mode, a full-screen game or a question for permission ends a duplication. A new one is
/// tried this often, for this long.
const AGAIN: Duration = Duration::from_millis(100);
const PATIENCE: Duration = Duration::from_secs(4);
const DRAW_TIME: Duration = Duration::from_secs(1);

/// The clock of `Picture::at`, in microseconds.
pub fn clock() -> i64 {
    let mut now = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut now) };
    micros(now)
}

fn micros(count: i64) -> i64 {
    static A_SECOND: LazyLock<i64> = LazyLock::new(|| {
        let mut count = 0;
        let _ = unsafe { QueryPerformanceFrequency(&mut count) };
        count.max(1)
    });
    (i128::from(count) * 1_000_000 / i128::from(*A_SECOND)) as i64
}

// ---- a display ----

/// A camera, as the displays know it. They forget it when it is dropped.
struct Eye {
    news: Mutex<News>,
    tell: Tell,
}

struct News {
    /// Which parts have changed since they were last asked for.
    changed: Vec<bool>,
    /// When the newest of them was taken, until it is encoded.
    fresh: Option<i64>,
    any: bool,
}

impl Eye {
    fn changed(&self, part: usize, at: i64) {
        {
            let mut news = self.news.lock();
            news.changed[part] = true;
            news.fresh = Some(at);
            news.any = true;
        }
        (self.tell)(Shot::Changed);
    }
}

enum Word {
    /// Tell the camera about changes. Answered when the display is there.
    Watch { eye: Weak<Eye>, part: usize, there: mpsc::Sender<Result<()>> },
    /// Fill `picture` with the newest one. Answered with whether that worked.
    Draw { picture: Nv12, done: mpsc::Sender<(Nv12, bool)> },
}

/// The threads that watch a display now.
static WATCHED: Mutex<Vec<(u32, mpsc::Sender<Word>)>> = Mutex::new(Vec::new());

/// Adds a camera to a display's thread, and starts that when it is the first.
fn look_at(display: u32, eye: &Arc<Eye>, part: usize) -> Result<mpsc::Sender<Word>> {
    let (there, answer) = mpsc::channel();
    let words = {
        let mut watched = WATCHED.lock();
        let word = Word::Watch { eye: Arc::downgrade(eye), part, there };
        let known = watched.iter().find(|w| w.0 == display).map(|w| w.1.clone());
        let words = known.unwrap_or_else(|| mpsc::channel().0);
        match words.send(word) {
            Ok(()) => words,
            // None yet, or it crashed.
            Err(mpsc::SendError(word)) => {
                let (words, heard) = mpsc::channel();
                std::thread::Builder::new().name("phone screen".into()).spawn(move || Watcher::new(display, heard).run())?;
                words.send(word).ok().context("The screen can't be watched")?;
                watched.retain(|w| w.0 != display);
                watched.push((display, words.clone()));
                words
            }
        }
    };
    answer.recv_timeout(PATIENCE * 2).context("Windows did not start capturing the screen in time")??;
    Ok(words)
}

struct Watcher {
    display: u32,
    words: mpsc::Receiver<Word>,
    eyes: Vec<Watching>,
    desktop: Option<Desktop>,
    /// Since when it can't be captured.
    lost: Option<Instant>,
}

struct Watching {
    eye: Weak<Eye>,
    part: usize,
    /// Until it was told that the display is there.
    there: Option<mpsc::Sender<Result<()>>>,
}

impl Watcher {
    fn new(display: u32, words: mpsc::Receiver<Word>) -> Self {
        Self { display, words, eyes: Vec::new(), desktop: None, lost: None }
    }

    fn run(mut self) {
        let mut wait = Duration::ZERO;
        loop {
            let until = Instant::now() + wait;
            while let Ok(word) = self.words.recv_timeout(until.saturating_duration_since(Instant::now())) { self.hear(word); }
            self.eyes.retain(|w| w.eye.strong_count() > 0);
            if self.eyes.is_empty() {
                // Nobody new can come while this is held.
                let mut watched = WATCHED.lock();
                let Ok(word) = self.words.try_recv() else {
                    // The next one can only begin when this has ended.
                    self.desktop = None;
                    watched.retain(|w| w.0 != self.display);
                    return;
                };
                drop(watched);
                self.hear(word);
            }
            wait = self.look();
        }
    }

    fn hear(&mut self, word: Word) {
        match word {
            Word::Watch { eye, part, there } => {
                let shown = self.desktop.as_ref().is_some_and(|desktop| desktop.latest.is_some() && desktop.doubt.is_none());
                if shown && let Some(eye) = eye.upgrade() { eye.changed(part, clock()); }
                self.eyes.push(Watching { eye, part, there: Some(there) });
                self.greet();
            }
            Word::Draw { mut picture, done } => {
                // While the display is lost, this is the last one from before.
                let drawn = self.desktop.as_mut().context("there is none yet").and_then(|desktop| desktop.draw(&mut picture));
                if let Err(e) = &drawn { tracing::debug!("A picture for a phone could not be made: {e:#}"); }
                let _ = done.send((picture, drawn.is_ok()));
            }
        }
    }

    /// Tells the new ones when the display is there.
    fn greet(&mut self) {
        if self.desktop.as_ref().is_none_or(|desktop| desktop.duplication.is_none()) { return; }
        for there in self.eyes.iter_mut().filter_map(|w| w.there.take()) { let _ = there.send(Ok(())); }
    }

    /// Answers with how long to listen before the next look.
    fn look(&mut self) -> Duration {
        match self.change() {
            Ok(change) => {
                self.lost = None;
                let Some(at) = change else { return Duration::ZERO };
                for w in &self.eyes {
                    if let Some(eye) = w.eye.upgrade() { eye.changed(w.part, at); }
                }
                // Whoever was told asks for it now.
                FRAME
            }
            Err(e) => {
                // Has to go before a new one can come.
                if let Some(desktop) = &mut self.desktop { desktop.duplication = None; }
                if self.lost.get_or_insert_with(Instant::now).elapsed() < PATIENCE {
                    tracing::debug!("Display {} has to be captured anew: {e:#}", self.display);
                    return AGAIN;
                }
                tracing::warn!("Display {} can't be captured: {e:#}", self.display);
                self.lost = None;
                let unable = e.downcast_ref::<Unable>().copied();
                for w in self.eyes.drain(..) {
                    match w.there {
                        Some(there) => {
                            let e = anyhow!("The screen can't be captured: {e:#}");
                            let _ = there.send(Err(match unable { Some(unable) => e.context(unable), None => e }));
                        }
                        None => if let Some(eye) = w.eye.upgrade() { (eye.tell)(Shot::Stopped { by_user: false }); },
                    }
                }
                Duration::ZERO
            }
        }
    }

    fn change(&mut self) -> Result<Option<i64>> {
        let desktop = match &mut self.desktop {
            Some(desktop) if desktop.duplication.is_some() => desktop,
            old => old.insert(Desktop::open(self.display)?),
        };
        let change = desktop.look();
        self.greet();
        change
    }
}

/// One display's picture on its graphics card.
struct Desktop {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: Option<IDXGIOutputDuplication>,
    /// Quarters to turn the picture right, so that it stands upright.
    turns: u8,
    latest: Option<Latest>,
    /// The first picture came with this, and it may be empty.
    doubt: Option<Instant>,
}

struct Latest {
    texture: ID3D11Texture2D,
    all: ID3D11ShaderResourceView,
    w: u32,
    h: u32,
    /// Its smaller copies are of this picture too.
    halved: bool,
    /// Where the processor reads each size.
    near: Vec<Option<ID3D11Texture2D>>,
}

fn made<T>(make: impl FnOnce(*mut Option<T>) -> windows::core::Result<()>) -> windows::core::Result<T> {
    let mut new = None;
    make(&mut new)?;
    new.ok_or_else(Error::empty)
}

impl Desktop {
    fn open(display: u32) -> Result<Self> {
        super::follow();
        let place = displays().into_iter().find(|d| d.id == display).context("the display is gone")?;
        let (x, y) = (place.x as i32, place.y as i32);
        let place = RECT { left: x, top: y, right: x + place.w as i32, bottom: y + place.h as i32 };
        let mut why = anyhow!("no graphics card has the display").context(Unable("Check that a monitor is connected and switched on."));
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            for adapter in (0..).map_while(|n| factory.EnumAdapters1(n).ok()) {
                for output in (0..).map_while(|n| adapter.EnumOutputs(n).ok()) {
                    let about = output.GetDesc()?;
                    if !about.AttachedToDesktop.as_bool() || about.DesktopCoordinates != place { continue; }
                    // Displays that show the same have the same place, and not each of them can be captured.
                    match Self::duplicate(&adapter, &output) {
                        Ok(desktop) => return Ok(desktop),
                        Err(e) => why = e.into(),
                    }
                }
            }
        }
        Err(why)
    }

    fn duplicate(adapter: &IDXGIAdapter1, output: &IDXGIOutput) -> windows::core::Result<Self> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                adapter, D3D_DRIVER_TYPE_UNKNOWN, None, D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context),
            )?;
            let (device, context) = (device.ok_or_else(Error::empty)?, context.ok_or_else(Error::empty)?);
            let duplication = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&device)?;
            let turns = match duplication.GetDesc().Rotation {
                DXGI_MODE_ROTATION_ROTATE90 => 1,
                DXGI_MODE_ROTATION_ROTATE180 => 2,
                DXGI_MODE_ROTATION_ROTATE270 => 3,
                _ => 0,
            };
            Ok(Self { device, context, duplication: Some(duplication), turns, latest: None, doubt: None })
        }
    }

    /// Waits a moment for a change, and answers with when it happened.
    fn look(&mut self) -> Result<Option<i64>> {
        let duplication = self.duplication.clone().context("it is gone")?;
        let (mut about, mut image) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
        match unsafe { duplication.AcquireNextFrame(LOOK, &mut about, &mut image) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(self.trusted()),
            acquired => acquired?,
        }
        // Without a time only the pointer moved. That is not in the picture, except on the rare PCs whose
        // graphics card can't draw it by itself.
        let new = about.LastPresentTime != 0;
        if new || self.latest.is_none() {
            self.keep(&image.context("there is no picture")?.cast()?)?;
            self.doubt = (!new).then(Instant::now);
        }
        unsafe { duplication.ReleaseFrame()? };
        Ok(if new { Some(micros(about.LastPresentTime)) } else { self.trusted() })
    }

    /// Now, when the first picture was in doubt for long enough.
    fn trusted(&mut self) -> Option<i64> {
        self.doubt.take_if(|since| since.elapsed() >= DOUBT).map(|_| clock())
    }

    /// Copies the picture, because Windows wants its own back.
    fn keep(&mut self, image: &ID3D11Texture2D) -> Result<()> {
        let mut about = D3D11_TEXTURE2D_DESC::default();
        unsafe { image.GetDesc(&mut about) };
        let (w, h) = (about.Width, about.Height);
        if self.latest.as_ref().is_none_or(|latest| (latest.w, latest.h) != (w, h)) {
            let texture = self.texture(w, h, D3D11_TEXTURE2D_DESC {
                // All sizes down to one pixel.
                MipLevels: 0,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
                ..Default::default()
            })?;
            let all = made(|new| unsafe { self.device.CreateShaderResourceView(&texture, None, Some(new)) })?;
            self.latest = Some(Latest { texture, all, w, h, halved: false, near: Vec::new() });
        }
        let Some(latest) = &mut self.latest else { bail!("it can't be kept") };
        unsafe { self.context.CopySubresourceRegion(&latest.texture, 0, 0, 0, 0, image, 0, None) };
        latest.halved = false;
        Ok(())
    }

    fn texture(&self, w: u32, h: u32, how: D3D11_TEXTURE2D_DESC) -> windows::core::Result<ID3D11Texture2D> {
        let about = D3D11_TEXTURE2D_DESC {
            Width: w, Height: h, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..how
        };
        made(|new| unsafe { self.device.CreateTexture2D(&about, None, Some(new)) })
    }

    /// Scales the newest picture to the size of `out`.
    fn draw(&mut self, out: &mut Nv12) -> Result<()> {
        let (size, turned) = ((out.w, out.h), self.turns % 2 == 1);
        let Some((w, h)) = self.latest.as_ref().map(|latest| (latest.w, latest.h)) else { bail!("there is none yet") };
        let level = halvings((w as usize, h as usize), if turned { (size.1, size.0) } else { size });
        let (w, h) = (w >> level, h >> level);
        let near = self.latest.as_ref().and_then(|latest| latest.near.get(level as usize)?.clone());
        let near = match near {
            Some(near) => near,
            None => self.texture(w, h, D3D11_TEXTURE2D_DESC {
                MipLevels: 1, Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Default::default()
            })?,
        };
        let Some(latest) = &mut self.latest else { bail!("there is none yet") };
        if latest.near.len() <= level as usize { latest.near.resize(level as usize + 1, None); }
        latest.near[level as usize] = Some(near.clone());
        unsafe {
            if level > 0 && !latest.halved {
                self.context.GenerateMips(&latest.all);
                latest.halved = true;
            }
            self.context.CopySubresourceRegion(&near, 0, 0, 0, 0, &latest.texture, level, None);
            let mut memory = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&near, 0, D3D11_MAP_READ, 0, Some(&mut memory))?;
            let line = memory.RowPitch as usize;
            let pixels = std::slice::from_raw_parts(memory.pData.cast::<u8>(), line * (h as usize - 1) + w as usize * 4);
            out.draw(&Pixels::new(pixels, line, w as usize, h as usize, self.turns));
            self.context.Unmap(&near, 0);
        }
        Ok(())
    }
}

// ---- a camera ----

struct Job {
    ask: Ask,
    at: i64,
    changed: Vec<bool>,
}

struct Screen {
    eye: Arc<Eye>,
    /// Closing it ends the thread that encodes.
    jobs: mpsc::Sender<Job>,
}

/// Shows `view` until the camera is dropped. Takes a moment, so not for async code.
pub fn watch(view: &View, rate: u32, tell: Tell) -> Result<Box<dyn Camera>> {
    let eye = Arc::new(Eye { news: Mutex::new(News { changed: vec![false; view.parts.len()], fresh: None, any: false }), tell });
    let (jobs, work) = mpsc::channel::<Job>();
    let (started, answer) = mpsc::channel();
    let (view, seen) = (view.clone(), Arc::clone(&eye));
    std::thread::Builder::new().name("phone video".into()).spawn(move || {
        // Media Foundation needs it for as long as there is an encoder.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        match Studio::new(&view, rate, &seen) {
            Ok(mut studio) => {
                let _ = started.send(Ok(()));
                for job in work { studio.answer(job, &seen); }
            }
            Err(e) => _ = started.send(Err(e)),
        }
        if com { unsafe { CoUninitialize() }; }
    })?;
    answer.recv_timeout(START_TIME).context("Windows did not start encoding the screen in time")??;
    Ok(Box::new(Screen { eye, jobs }))
}

impl Camera for Screen {
    fn take(&mut self, ask: Ask) -> bool {
        let job = {
            let mut news = self.eye.news.lock();
            if !news.any { return false; }
            let fresh = news.fresh.take();
            if fresh.is_none() && !ask.again { return false; }
            Job { ask, at: fresh.unwrap_or_else(clock), changed: news.changed.iter_mut().map(std::mem::take).collect() }
        };
        let taken = self.jobs.send(job).is_ok();
        if !taken { (self.eye.tell)(Shot::Stopped { by_user: false }); }
        taken
    }
}

/// Puts together and encodes what a camera sees.
struct Studio {
    encoder: Encoder,
    parts: Vec<Shown>,
    /// All displays together. With only one, its picture is all there is.
    all: Option<Nv12>,
}

struct Shown {
    at: Part,
    words: mpsc::Sender<Word>,
    /// `None` while the display's thread has it.
    picture: Option<Nv12>,
    /// The display has a newer one.
    old: bool,
    /// It is not just black.
    drawn: bool,
}

impl Studio {
    fn new(view: &View, rate: u32, eye: &Arc<Eye>) -> Result<Self> {
        let encoder = Encoder::new(view.w, view.h, rate)?;
        let parts = view.parts.iter().enumerate().map(|(n, at)| {
            Ok(Shown { words: look_at(at.display, eye, n)?, picture: Some(Nv12::black(at.w, at.h)), at: at.clone(), old: true, drawn: false })
        }).collect::<Result<Vec<_>>>()?;
        let alone = matches!(&view.parts[..], [only] if (only.x, only.y, only.w, only.h) == (0, 0, view.w, view.h));
        Ok(Self { encoder, parts, all: (!alone).then(|| Nv12::black(view.w, view.h)) })
    }

    fn answer(&mut self, job: Job, eye: &Eye) {
        let picture = self.encode(job);
        if let Err(e) = &picture { tracing::warn!("{e:#}"); }
        let failed = picture.is_err();
        (eye.tell)(Shot::Picture(picture.unwrap_or_default()));
        if failed { (eye.tell)(Shot::Stopped { by_user: false }); }
    }

    fn encode(&mut self, job: Job) -> Result<Option<Picture>> {
        self.draw(&job.changed)?;
        if !self.parts.iter().any(|part| part.drawn) { return Ok(None); }
        let alone = self.parts.first().and_then(|part| part.picture.as_ref());
        let image = self.all.as_ref().or(alone).context("The picture is gone")?;
        self.encoder.encode(image, job.at, job.ask)
    }

    /// Gets the newest picture of the displays that have one, all at the same time.
    fn draw(&mut self, changed: &[bool]) -> Result<()> {
        let mut asked = Vec::new();
        for (part, changed) in self.parts.iter_mut().zip(changed) {
            part.old |= changed;
            if !part.old { continue; }
            let picture = part.picture.take().context("The picture is gone")?;
            let (done, answer) = mpsc::channel();
            part.words.send(Word::Draw { picture, done }).ok().context("The display is not watched any more")?;
            asked.push((part, answer));
        }
        for (part, answer) in asked {
            let (picture, drawn) = answer.recv_timeout(DRAW_TIME).context("The display's picture did not come in time")?;
            if drawn {
                (part.old, part.drawn) = (false, true);
                if let Some(all) = &mut self.all { all.put(&picture, part.at.x, part.at.y); }
            }
            part.picture = Some(picture);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_goes_on_in_microseconds() {
        let (started, before) = (Instant::now(), clock());
        std::thread::sleep(Duration::from_millis(20));
        let passed = clock() - before;
        assert!((19_000..=started.elapsed().as_micros() as i64 + 2).contains(&passed), "{passed}");
    }

    #[test]
    fn a_camera_takes_each_change_once_and_again_only_when_asked() {
        let (tell, told) = mpsc::channel();
        let news = News { changed: vec![false; 2], fresh: None, any: false };
        let eye = Arc::new(Eye { news: Mutex::new(news), tell: Arc::new(move |shot| { let _ = tell.send(shot); }) });
        let (jobs, work) = mpsc::channel();
        let mut camera = Screen { eye: Arc::clone(&eye), jobs };
        let ask = Ask { key: false, again: false, rate: 1 };
        assert!(!camera.take(Ask { again: true, ..ask }), "there is nothing yet");
        eye.changed(1, 5);
        eye.changed(1, 7);
        assert!(told.try_iter().eq([Shot::Changed, Shot::Changed]));
        assert!(camera.take(ask) && !camera.take(ask) && camera.take(Ask { again: true, ..ask }));
        let first = work.recv().unwrap();
        assert_eq!((first.at, first.changed), (7, vec![false, true]));
        let again = work.recv().unwrap();
        assert!(again.at > 7 && again.changed == [false, false]);
        drop(work);
        eye.changed(0, 8);
        assert!(!camera.take(ask));
        assert!(told.try_iter().eq([Shot::Changed, Shot::Stopped { by_user: false }]));
    }

    /// Records this PC's screen, and needs one: `cargo test -p buadive-cursor windows_real -- --ignored --nocapture`.
    /// `OUT` names a file for the video of the main display, `SECONDS` says how long.
    #[test]
    #[ignore]
    fn windows_real_screen_becomes_video_for_two_phones() {
        let _ = unsafe { windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let seconds = std::env::var("SECONDS").ok().and_then(|s| s.parse().ok()).unwrap_or(4);
        let all = displays();
        println!("{all:?}");
        let main = all.iter().find(|d| d.main).unwrap();
        // The same display twice at once, then once more as soon as those are gone.
        for (monitor, max) in [(Some(main.id), 1920), (Some(main.id), 1000)] {
            let views = [View::of(&all, monitor, max).unwrap(), View::of(&all, None, 1280).unwrap()];
            let mut phones = views.map(|view| {
                println!("{view:?}");
                let (tx, rx) = mpsc::channel();
                let started = Instant::now();
                let camera = watch(&view, 4_000_000, Arc::new(move |shot| { let _ = tx.send((clock(), shot)); })).unwrap();
                println!("started after {:?}", started.elapsed());
                (camera, rx, false, Vec::new(), Vec::new())
            });
            let started = Instant::now();
            while started.elapsed().as_secs() < seconds {
                for (camera, shots, busy, late, file) in &mut phones {
                    while let Ok((at, shot)) = shots.try_recv() {
                        match shot {
                            Shot::Changed => {}
                            Shot::Picture(picture) => {
                                assert!(std::mem::take(busy), "an answer nobody asked for");
                                let Some(picture) = picture else { println!("no picture"); continue };
                                late.push(at - picture.at as i64);
                                file.extend(picture.data);
                            }
                            stopped => panic!("{stopped:?}"),
                        }
                    }
                    if !*busy {
                        let ask = Ask { key: late.is_empty(), again: false, rate: 4_000_000 };
                        *busy = camera.take(ask) || camera.take(Ask { again: late.len() < 5, ..ask });
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            for (n, (_, _, _, late, file)) in phones.iter_mut().enumerate() {
                assert!(late.len() >= 5, "only {} pictures", late.len());
                late.sort();
                println!("{} pictures, {} kB, change to encoded: median {} us, 95% {} us", late.len(), file.len() / 1000, late[late.len() / 2], late[late.len() * 95 / 100]);
                if n == 0 && let Ok(out) = std::env::var("OUT") { std::fs::write(out, file).unwrap(); }
            }
        }
    }
}
