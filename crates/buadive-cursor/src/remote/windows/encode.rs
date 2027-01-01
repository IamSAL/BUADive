//! H.264 for one picture size, each picture ready before the next one goes in.
//!
//! Through Media Foundation, with the encoder of the graphics card or else Windows' own. It gets the
//! pictures from normal memory, so it need not be on the card that shows them.
use super::capture::clock;
use crate::remote::nv12::Nv12;
use crate::remote::{Ask, Picture, Unable, annex_b};
use anyhow::{Context, Result, anyhow, bail};
use std::mem::{ManuallyDrop, transmute};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{Error, GUID, HRESULT, Interface, VARIANT, s, w};

const FPS: u32 = 60;
/// A picture takes a few milliseconds, but the first one can wait for the graphics card to wake up.
const FIRST: Duration = Duration::from_secs(3);
const LATER: Duration = Duration::from_millis(500);
/// Media Foundation counts time in tenths of a microsecond.
const TICKS: i64 = 10;
/// Encoders may leave out a picture to keep to their rate, but not many in a row.
const MISSED: u32 = 3;
/// Some encoders count the pictures between two key frames in 16 bits.
const FAR_APART: u32 = 65_520;
/// What hardware says when it takes a picture, and when it has one.
const TAKES: MF_EVENT_TYPE = METransformNeedInput;
const HAS: MF_EVENT_TYPE = METransformHaveOutput;

type Made<T> = *mut Option<T>;

/// The parts of mfplat.dll this needs. Loaded late, because without the Media Feature Pack Windows N
/// doesn't have it, and Dive has to start there too.
struct Mf {
    find: unsafe extern "system" fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, *mut *mut Option<IMFActivate>, *mut u32) -> HRESULT,
    media_type: unsafe extern "system" fn(Made<IMFMediaType>) -> HRESULT,
    sample: unsafe extern "system" fn(Made<IMFSample>) -> HRESULT,
    /// Size, and alignment less one.
    buffer: unsafe extern "system" fn(u32, u32, Made<IMFMediaBuffer>) -> HRESULT,
}

static MF: LazyLock<windows::core::Result<Mf>> = LazyLock::new(Mf::load);

fn made<T>(make: impl FnOnce(Made<T>) -> HRESULT) -> windows::core::Result<T> {
    let mut new = None;
    make(&mut new).ok()?;
    new.ok_or_else(Error::empty)
}

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

impl Mf {
    fn load() -> windows::core::Result<Self> {
        unsafe {
            let dll = LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let get = |name| GetProcAddress(dll, name).ok_or_else(Error::from_win32);
            // Each as Microsoft documents it.
            let mf = Self {
                find: transmute(get(s!("MFTEnumEx"))?),
                media_type: transmute(get(s!("MFCreateMediaType"))?),
                sample: transmute(get(s!("MFCreateSample"))?),
                buffer: transmute(get(s!("MFCreateAlignedMemoryBuffer"))?),
            };
            let start: unsafe extern "system" fn(u32, u32) -> HRESULT = transmute(get(s!("MFStartup"))?);
            start(MF_VERSION, MFSTARTUP_NOSOCKET).ok()?;
            Ok(mf)
        }
    }

    /// The best one first.
    fn encoders(&self, kind: MFT_ENUM_FLAG) -> Vec<IMFActivate> {
        let video = |subtype| MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
        let (from, to) = (video(MFVideoFormat_NV12), video(MFVideoFormat_H264));
        let (mut found, mut count) = (std::ptr::null_mut(), 0);
        unsafe {
            let flags = (kind | MFT_ENUM_FLAG_SORTANDFILTER).0 as u32;
            if (self.find)(MFT_CATEGORY_VIDEO_ENCODER, flags, &from, &to, &mut found, &mut count).is_err() || found.is_null() { return Vec::new(); }
            let all = (0..count as usize).filter_map(|n| found.add(n).read()).collect();
            CoTaskMemFree(Some(found.cast()));
            all
        }
    }

    fn video(&self, subtype: &GUID, w: usize, h: usize) -> windows::core::Result<IMFMediaType> {
        unsafe {
            let video = made(|new| (self.media_type)(new))?;
            video.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            video.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            video.SetUINT64(&MF_MT_FRAME_SIZE, pair(w as u32, h as u32))?;
            video.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1))?;
            video.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            video.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            Ok(video)
        }
    }

    /// With `size` bytes of room.
    fn sample(&self, size: u32, alignment: u32) -> windows::core::Result<IMFSample> {
        unsafe {
            let buffer = made(|new| (self.buffer)(size, alignment.saturating_sub(1), new))?;
            let sample = made(|new| (self.sample)(new))?;
            sample.AddBuffer(&buffer)?;
            Ok(sample)
        }
    }
}

/// What came out of the encoder.
enum Out {
    /// With its time.
    Picture(i64, Vec<u8>),
    /// It wants to be asked again.
    Changed,
    Nothing,
}

/// Stays on the thread that made it, which has to have COM.
pub(super) struct Encoder {
    mf: &'static Mf,
    activate: IMFActivate,
    transform: IMFTransform,
    settings: ICodecAPI,
    /// Hardware says when it takes and has pictures. Without this, each one is encoded at once.
    events: Option<IMFMediaEventGenerator>,
    /// How many pictures it takes before it says so again.
    takes: u32,
    input: u32,
    output: u32,
    rate: u32,
    last: i64,
    /// Pictures that never came out since the last one that did.
    missed: u32,
    /// The phone will never get one that the next ones are made from, so it has to be a key frame.
    restart: bool,
    wait: Duration,
}

impl Encoder {
    pub fn new(w: usize, h: usize, rate: u32) -> Result<Self> {
        let mf = MF.as_ref().map_err(|e| {
            anyhow!("mfplat.dll: {e}").context(Unable("Windows' video parts are missing. An N edition needs Microsoft's Media Feature Pack."))
        })?;
        let mut why = anyhow!("Windows has no H.264 encoder");
        for kind in [MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT] {
            for activate in mf.encoders(kind) {
                let name = name(&activate);
                match Self::start(mf, activate, w, h, rate).and_then(|mut encoder| encoder.prove(w, h).map(|()| encoder)) {
                    Ok(encoder) => {
                        tracing::info!("{name} encodes {w}x{h} pictures for a phone");
                        return Ok(encoder);
                    }
                    Err(e) => {
                        tracing::info!("{name} can't encode {w}x{h} pictures: {e:#}");
                        why = e;
                    }
                }
            }
        }
        Err(why.context(format!("This PC can't encode a {w}x{h} picture")))
    }

    fn start(mf: &'static Mf, activate: IMFActivate, w: usize, h: usize, rate: u32) -> Result<Self> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let about = transform.GetAttributes().ok();
            let speaks = about.filter(|about| about.GetUINT32(&MF_TRANSFORM_ASYNC).is_ok_and(|yes| yes != 0));
            if let Some(about) = &speaks { about.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?; }
            let settings = transform.cast().context("it has no settings")?;
            let events = speaks.map(|_| transform.cast()).transpose()?;
            // From here on dropping it shuts it down.
            let mut encoder = Self {
                mf, activate, transform, settings, events, takes: 0, input: 0, output: 0, rate, last: clock(), missed: 0, restart: false, wait: FIRST,
            };
            encoder.set(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR.0 as u32).context("no constant rate")?;
            encoder.set(&CODECAPI_AVEncCommonMeanBitRate, rate).context("no rate")?;
            // Not every encoder knows these. `prove` finds out when it matters.
            let _ = encoder.set(&CODECAPI_AVLowLatencyMode, true);
            let _ = encoder.set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0u32);
            let _ = encoder.set(&CODECAPI_AVEncMPVGOPSize, FAR_APART);
            // Without a graphics card to do it, every millisecond of it is felt.
            if encoder.events.is_none() { let _ = encoder.set(&CODECAPI_AVEncCommonQualityVsSpeed, 0u32); }

            let (mut input, mut output) = ([0], [0]);
            // Those that don't answer have only number 0.
            if encoder.transform.GetStreamIDs(&mut input, &mut output).is_ok() { [encoder.input, encoder.output] = [input[0], output[0]]; }
            let video = mf.video(&MFVideoFormat_H264, w, h)?;
            video.SetUINT32(&MF_MT_AVG_BITRATE, rate)?;
            let profile = |profile: eAVEncH264VProfile| {
                video.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)?;
                encoder.transform.SetOutputType(encoder.output, &video, 0)
            };
            profile(eAVEncH264VProfile_Base).or_else(|_| profile(eAVEncH264VProfile_Main)).context("it refuses the video")?;
            encoder.transform.SetInputType(encoder.input, &mf.video(&MFVideoFormat_NV12, w, h)?, 0).context("it refuses the pictures")?;
            encoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            encoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(encoder)
        }
    }

    fn set(&self, what: &GUID, value: impl Into<VARIANT>) -> windows::core::Result<()> {
        unsafe { self.settings.SetValue(what, &value.into()) }
    }

    /// An encoder that agrees to everything can still fail, or keep pictures until more come. So it
    /// makes two before it is trusted, the second with everything that can change later.
    fn prove(&mut self, w: usize, h: usize) -> Result<()> {
        let (black, rate) = (Nv12::black(w, h), self.rate);
        self.encode(&black, clock(), Ask { key: false, again: false, rate })?.context("it keeps the first picture")?;
        let second = self.encode(&black, clock(), Ask { key: true, again: false, rate: rate / 4 * 3 })?.context("it keeps the second picture")?;
        if !second.key { bail!("it makes no key frame when asked"); }
        self.restart = true;
        self.wait = LATER;
        Ok(())
    }

    /// `image` is of the encoder's size. `None` when the encoder left it out.
    pub fn encode(&mut self, image: &Nv12, at: i64, ask: Ask) -> Result<Option<Picture>> {
        self.last = at.max(self.last + 1);
        self.ready()?;
        if ask.rate != self.rate {
            self.set(&CODECAPI_AVEncCommonMeanBitRate, ask.rate).context("The encoder refused another rate")?;
            self.rate = ask.rate;
        }
        if ask.key || self.restart { self.set(&CODECAPI_AVEncVideoForceKeyFrame, 1u32).context("The encoder refused a key frame")?; }
        self.put(image)?;
        let picture = match self.get()? {
            // One left out to keep to the rate is missed by nobody, and a key frame would only cost more.
            None => None,
            Some(data) => {
                let picture = annex_b::picture(&data, &self.header().unwrap_or_default()).filter(|(key, _)| *key || !self.restart);
                self.restart = picture.is_none();
                picture
            }
        };
        self.missed = if picture.is_some() { 0 } else { self.missed + 1 };
        if self.missed >= MISSED { bail!("The encoder makes no pictures any more"); }
        Ok(picture.map(|(key, data)| Picture { key, at: self.last as u64, data }))
    }

    /// SPS and PPS, for encoders that keep them out of the pictures.
    fn header(&self) -> windows::core::Result<Vec<u8>> {
        unsafe {
            let video = self.transform.GetOutputCurrentType(self.output)?;
            let mut sets = vec![0; video.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
            video.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut sets, None)?;
            Ok(sets)
        }
    }

    /// Waits until it takes a picture.
    fn ready(&mut self) -> Result<()> {
        let until = Instant::now() + self.wait;
        while self.events.is_some() && self.takes == 0 {
            match self.hear(until)? {
                None => bail!("The encoder takes no more pictures"),
                Some(TAKES) => self.takes += 1,
                // It is late, and the phone was told not to wait for it.
                Some(HAS) => if let Out::Picture(..) = self.take()? { self.restart = true; },
                Some(_) => {}
            }
        }
        Ok(())
    }

    fn put(&mut self, image: &Nv12) -> Result<()> {
        unsafe {
            let mut info = MFT_INPUT_STREAM_INFO::default();
            self.transform.GetInputStreamInfo(self.input, &mut info)?;
            let size = image.data.len() as u32;
            let sample = self.mf.sample(size.max(info.cbSize), info.cbAlignment)?;
            let buffer = sample.GetBufferByIndex(0)?;
            let mut to = std::ptr::null_mut();
            buffer.Lock(&mut to, None, None)?;
            to.copy_from_nonoverlapping(image.data.as_ptr(), image.data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
            sample.SetSampleTime(self.last * TICKS)?;
            sample.SetSampleDuration(1_000_000 / i64::from(FPS) * TICKS)?;
            self.transform.ProcessInput(self.input, &sample, 0).context("The encoder failed")?;
        }
        self.takes = self.takes.saturating_sub(1);
        Ok(())
    }

    /// What became of the picture that was put in last.
    fn get(&mut self) -> Result<Option<Vec<u8>>> {
        let until = Instant::now() + self.wait;
        loop {
            if self.events.is_some() {
                match self.hear(until)? {
                    None => return Ok(None),
                    Some(HAS) => {}
                    Some(TAKES) => { self.takes += 1; continue }
                    Some(_) => continue,
                }
            }
            match self.take()? {
                // From before, and not just rounded.
                Out::Picture(at, _) if self.missed > 0 && at < (self.last - 1000) * TICKS => self.restart = true,
                Out::Picture(_, data) => return Ok(Some(data)),
                Out::Changed => {}
                Out::Nothing => return Ok(None),
            }
        }
    }

    /// The next thing the hardware says, or `None` when it says nothing in time.
    fn hear(&self, until: Instant) -> Result<Option<MF_EVENT_TYPE>> {
        let events = self.events.as_ref().context("It never speaks")?;
        loop {
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => unsafe {
                    event.GetStatus()?.ok().context("The encoder failed")?;
                    return Ok(Some(MF_EVENT_TYPE(event.GetType()? as i32)));
                },
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {}
                Err(e) => return Err(e).context("The encoder failed"),
            }
            if Instant::now() >= until { return Ok(None); }
            // Waiting inside `GetEvent` could never be ended.
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn take(&mut self) -> Result<Out> {
        unsafe {
            let info = self.transform.GetOutputStreamInfo(self.output)?;
            let its_own = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
            let room = if its_own { None } else { Some(self.mf.sample(info.cbSize, info.cbAlignment)?) };
            let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: self.output, pSample: ManuallyDrop::new(room), ..Default::default() }];
            let mut status = 0;
            let done = self.transform.ProcessOutput(0, &mut out, &mut status);
            let [out] = out;
            drop(ManuallyDrop::into_inner(out.pEvents));
            let sample = ManuallyDrop::into_inner(out.pSample);
            match done {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(Out::Nothing),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let video = self.transform.GetOutputAvailableType(self.output, 0)?;
                    self.transform.SetOutputType(self.output, &video, 0).context("The encoder refused its own video")?;
                    return Ok(Out::Changed);
                }
                done => done.context("The encoder failed")?,
            }
            let Some(sample) = sample else { return Ok(Out::Nothing) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut from, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut from, None, Some(&mut len))?;
            let data = if from.is_null() { Vec::new() } else { std::slice::from_raw_parts(from, len as usize).to_vec() };
            buffer.Unlock()?;
            Ok(Out::Picture(sample.GetSampleTime().unwrap_or(0), data))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

fn name(activate: &IMFActivate) -> String {
    let mut name = [0; 128];
    let mut len = 0;
    match unsafe { activate.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, Some(&mut len)) } {
        Ok(()) => String::from_utf16_lossy(&name[..len as usize]),
        Err(_) => "An encoder without a name".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

    /// Colours that move, as `n` pictures of a screen would.
    fn moving(w: usize, h: usize, n: usize) -> Nv12 {
        let mut image = Nv12::black(w, h);
        for y in 0..h {
            for x in 0..w { image.data[y * w + x] = 16 + ((x + n * 8) / 16 % 2 * 100 + y / 8 % 100) as u8; }
        }
        image
    }

    /// Needs this PC's encoder: `cargo test -p buadive-cursor windows_real -- --ignored --nocapture`.
    /// `OUT` names a file for the video.
    #[test]
    #[ignore]
    fn windows_real_encoder_answers_every_picture_at_once() {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let mut file = Vec::new();
        for (w, h) in [(1280, 720), (1920, 1080), (1716, 542), (608, 1080)] {
            let started = Instant::now();
            let mut encoder = Encoder::new(w, h, 4_000_000).unwrap();
            println!("{w}x{h}: {} after {:?}", name(&encoder.activate), started.elapsed());
            let (mut took, mut sizes, mut last) = (Vec::new(), Vec::new(), 0);
            for n in 0..120 {
                let ask = Ask { key: n == 60, again: false, rate: if n < 30 { 4_000_000 } else { 1_000_000 } };
                let image = moving(w, h, n);
                let at = Instant::now();
                let picture = encoder.encode(&image, clock(), ask).unwrap().unwrap_or_else(|| panic!("no picture {n}"));
                took.push(at.elapsed());
                sizes.push(picture.data.len());
                assert_eq!(picture.key, n == 0 || n == 60, "{n}");
                assert!(picture.at > last, "{n}");
                last = picture.at;
                if picture.key { assert!(picture.data.starts_with(&[0, 0, 0, 1]) && picture.data[4] & 31 == 7, "{n}: {:02x?}", &picture.data[..20]); }
                if n == 0 { println!("starts with {:02x?}", &picture.data[..40]); }
                if (w, h) == (1280, 720) { file.extend(picture.data); }
                std::thread::sleep(Duration::from_millis(10));
            }
            took.sort();
            println!("median {:?}, 95% {:?}, most {:?}, {} kB, second half {} kB", took[60], took[114], took[119],
                sizes.iter().sum::<usize>() / 1000, sizes[61..].iter().sum::<usize>() / 1000);
        }
        if let Ok(out) = std::env::var("OUT") { std::fs::write(out, file).unwrap(); }
    }
}
