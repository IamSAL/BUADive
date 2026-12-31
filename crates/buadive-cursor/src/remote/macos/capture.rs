//! The screen as it changes, through one ScreenCaptureKit stream for each display.
use super::encode::{Encoder, FPS};
use crate::remote::{Ask, Camera, Shot, Tell, View};
use crate::screenshot::{display_filter, forget_filters};
use anyhow::{Result, anyhow};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime, CMTimeScale};
use objc2_core_video::*;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString};
use objc2_screen_capture_kit::{
    SCFrameStatus, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoDirtyRects, SCStreamFrameInfoStatus,
    SCStreamOutput, SCStreamOutputType,
};
use parking_lot::Mutex;
use std::ptr::{NonNull, null_mut};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const START_TIME: Duration = Duration::from_secs(5);
/// Someone pressed Stop in the menu bar's screen recording menu.
const STOPPED_BY_USER: isize = -3817;

type Pixels = CFRetained<CVPixelBuffer>;

/// The newest picture of each display.
#[derive(Default)]
struct Latest {
    parts: Vec<Option<Pixels>>,
    /// When the newest one was taken, until it is encoded.
    fresh: Option<i64>,
}

/// Pixel buffers are only read once they are here.
unsafe impl Send for Latest {}

struct Sink {
    part: usize,
    latest: Arc<Mutex<Latest>>,
    tell: Tell,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "BUADiveScreenOutput"]
    #[ivars = Sink]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn frame(&self, _: &SCStream, sample: &CMSampleBuffer, _: SCStreamOutputType) {
            if !changed(sample) { return; }
            let Some(pixels) = (unsafe { sample.image_buffer() }) else { return };
            let sink = self.ivars();
            {
                let mut latest = sink.latest.lock();
                latest.parts[sink.part] = Some(pixels);
                latest.fresh = Some(micros(unsafe { sample.presentation_time_stamp() }));
            }
            (sink.tell)(Shot::Changed);
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn stopped(&self, _: &SCStream, error: &NSError) {
            tracing::info!("Showing the screen on a phone stopped: {}", error.localizedDescription());
            (self.ivars().tell)(Shot::Stopped { by_user: error.code() == STOPPED_BY_USER });
        }
    }
);

/// ScreenCaptureKit also reports when nothing changed.
fn changed(sample: &CMSampleBuffer) -> bool {
    unsafe {
        let Some(about) = sample.sample_attachments_array(false) else { return false };
        // Toll-free bridged: an array of dictionaries.
        let about: &NSArray<NSDictionary<NSString>> = &*std::ptr::from_ref(&*about).cast();
        let Some(about) = about.firstObject() else { return false };
        let complete = about.objectForKey(SCStreamFrameInfoStatus)
            .and_then(|status| status.downcast::<NSNumber>().ok())
            .is_some_and(|status| status.integerValue() == SCFrameStatus::Complete.0);
        let nowhere = about.objectForKey(SCStreamFrameInfoDirtyRects)
            .and_then(|rects| rects.downcast::<NSArray>().ok())
            .is_some_and(|rects| rects.is_empty());
        complete && !nowhere
    }
}

fn micros(time: CMTime) -> i64 {
    (unsafe { time.seconds() } * 1e6) as i64
}

/// The clock of `Picture::at`.
pub fn clock() -> i64 {
    micros(unsafe { CMClock::host_time_clock().time() })
}

struct Stream {
    stream: Retained<SCStream>,
    /// The stream doesn't keep it alive.
    _output: Retained<Output>,
}

/// ScreenCaptureKit may be called from any thread.
unsafe impl Send for Stream {}

impl Stream {
    fn start(display: u32, (w, h): (usize, usize), sink: Sink) -> Result<Self> {
        let filter = display_filter(display)?;
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setWidth(w);
            config.setHeight(h);
            config.setPreservesAspectRatio(false);
            config.setShowsCursor(false);
            config.setMinimumFrameInterval(CMTime::new(1, FPS as CMTimeScale));
            config.setPixelFormat(kCVPixelFormatType_32BGRA);
            config.setColorSpaceName(kCGColorSpaceSRGB);
            // One newest, one being encoded, and room for the next ones.
            config.setQueueDepth(5);
        }
        let output = Output::alloc().set_ivars(sink);
        let output: Retained<Output> = unsafe { msg_send![super(output), init] };
        let queue = DispatchQueue::new("BUADive.phone.screen", None);
        let stream = unsafe {
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(), &filter, &config, Some(ProtocolObject::from_ref(&*output)),
            );
            stream.addStreamOutput_type_sampleHandlerQueue_error(ProtocolObject::from_ref(&*output), SCStreamOutputType::Screen, Some(&queue))
                .map_err(|e| anyhow!("Screen capture failed: {}", e.localizedDescription()))?;
            stream
        };
        // From here on dropping it stops it, also when the answer comes too late.
        let started = Self { stream, _output: output };
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.send(unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string()));
        });
        unsafe { started.stream.startCaptureWithCompletionHandler(Some(&done)) };
        match rx.recv_timeout(START_TIME) {
            Ok(None) => Ok(started),
            Ok(Some(error)) => Err(anyhow!("Screen capture failed: {error}")),
            Err(_) => Err(anyhow!("macOS did not start capturing the screen in time")),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}

struct Screen {
    /// Stopped before the encoder goes.
    _streams: Vec<Stream>,
    latest: Arc<Mutex<Latest>>,
    encoder: Encoder,
    /// Where each display goes in the picture: `x`, `y`.
    places: Vec<(usize, usize)>,
    tell: Tell,
}

/// Shows `view` until the camera is dropped. Takes a moment, so not for async code.
pub fn watch(view: &View, rate: u32, tell: Tell) -> Result<Box<dyn Camera>> {
    let encoder = Encoder::new(view.w, view.h, rate)?;
    let latest = Arc::new(Mutex::new(Latest { parts: vec![None; view.parts.len()], fresh: None }));
    let streams = view.parts.iter().enumerate()
        .map(|(part, p)| Stream::start(p.display, (p.w, p.h), Sink { part, latest: Arc::clone(&latest), tell: Arc::clone(&tell) }))
        .collect::<Result<Vec<_>>>().inspect_err(|_| forget_filters())?;
    let places = view.parts.iter().map(|p| (p.x, p.y)).collect();
    Ok(Box::new(Screen { _streams: streams, latest, encoder, places, tell }))
}

impl Camera for Screen {
    fn take(&mut self, ask: Ask) -> bool {
        let (parts, at) = {
            let mut latest = self.latest.lock();
            if latest.parts.iter().all(Option::is_none) { return false; }
            let fresh = latest.fresh.take();
            if fresh.is_none() && !ask.again { return false; }
            (latest.parts.clone(), fresh.unwrap_or_else(clock))
        };
        let pixels = match &parts[..] {
            [Some(only)] => Some(only.clone()),
            _ => self.encoder.pool().and_then(|pool| together(&pool, &parts, &self.places)),
        };
        let Some(pixels) = pixels else {
            tracing::warn!("The displays could not be put together for a phone");
            return false;
        };
        let encoded = self.encoder.encode(&pixels, at, ask, Arc::clone(&self.tell));
        if let Err(e) = &encoded {
            tracing::warn!("{e:#}");
            (self.tell)(Shot::Stopped { by_user: false });
        }
        encoded.is_ok()
    }
}

/// One picture of several displays, black where there is none.
fn together(pool: &CVPixelBufferPool, parts: &[Option<Pixels>], places: &[(usize, usize)]) -> Option<Pixels> {
    let mut all = null_mut();
    unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut all)) };
    let all = unsafe { CFRetained::from_raw(NonNull::new(all)?) };
    let (w, h) = (CVPixelBufferGetWidth(&all), CVPixelBufferGetHeight(&all));
    pixels(&all, CVPixelBufferLockFlags(0), |to, line| {
        unsafe { to.write_bytes(0, line * h) };
        for (part, &(x, y)) in parts.iter().zip(places) {
            let Some(part) = part else { continue };
            let wide = CVPixelBufferGetWidth(part).min(w.saturating_sub(x)) * 4;
            let high = CVPixelBufferGetHeight(part).min(h.saturating_sub(y));
            pixels(part, CVPixelBufferLockFlags::ReadOnly, |from, step| for row in 0..high {
                unsafe { std::ptr::copy_nonoverlapping(from.add(row * step), to.add((y + row) * line + x * 4), wide) };
            })?;
        }
        Some(())
    })??;
    Some(all)
}

/// Gives `work` the first pixel and the bytes in a line.
fn pixels<T>(buffer: &CVPixelBuffer, how: CVPixelBufferLockFlags, work: impl FnOnce(*mut u8, usize) -> T) -> Option<T> {
    unsafe {
        if CVPixelBufferLockBaseAddress(buffer, how) != 0 { return None; }
        let done = work(CVPixelBufferGetBaseAddress(buffer).cast(), CVPixelBufferGetBytesPerRow(buffer));
        CVPixelBufferUnlockBaseAddress(buffer, how);
        Some(done)
    }
}
