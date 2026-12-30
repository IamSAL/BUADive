//! Hardware H.264 for one picture size, each picture ready as soon as it is encoded.
//!
//! The session's settings and the conversion to Annex B follow vercel-labs/screen-relay's
//! `src/engine/backends/macos/vt_encoder.mm`. Copyright 2026 Vercel Inc., Apache License 2.0
//! (`LICENSE-screen-relay.txt`). Changed: written in Rust, for Constrained
//! Baseline only.
use super::{Ask, Picture, Shot, Tell};
use anyhow::{Result, anyhow, bail};
use block2::RcBlock;
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetH264ParameterSetAtIndex, kCMSampleAttachmentKey_NotSync, kCMTimeInvalid,
    kCMVideoCodecType_H264,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferPool, kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
};
use objc2_video_toolbox::*;
use std::ptr::{NonNull, null_mut};

pub(super) const FPS: i32 = 60;
const MICROS: i32 = 1_000_000;

pub(super) struct Encoder {
    session: CFRetained<VTCompressionSession>,
    rate: u32,
    last: i64,
}

/// VideoToolbox sessions may be used from any thread, one call at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(w: usize, h: usize, rate: u32) -> Result<Self> {
        let mut session = null_mut();
        let status = unsafe {
            // Not with `EnableLowLatencyRateControl`: it is no faster, and after a key frame it drops
            // pictures for seconds unless 60 of them come every second.
            let wanted = CFDictionary::<CFString, CFType>::from_slices(
                &[kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder], &[CFBoolean::new(true)],
            );
            // Only for `pool`: anything ScreenCaptureKit makes can be encoded.
            let bgra = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
            let pictures = CFDictionary::<CFString, CFType>::from_slices(&[kCVPixelBufferPixelFormatTypeKey], &[&bgra]);
            VTCompressionSession::create(
                None, w as i32, h as i32, kCMVideoCodecType_H264, Some(wanted.as_opaque()), Some(pictures.as_opaque()), None, None, null_mut(),
                NonNull::from(&mut session),
            )
        };
        let session = NonNull::new(session).filter(|_| status == 0)
            .ok_or_else(|| anyhow!("This Mac can't encode a {w}x{h} picture ({status})"))?;
        let mut encoder = Self { session: unsafe { CFRetained::from_raw(session) }, rate: 0, last: 0 };
        unsafe {
            encoder.set(kVTCompressionPropertyKey_RealTime, CFBoolean::new(true))?;
            encoder.set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, CFBoolean::new(true))?;
            encoder.set(kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false))?;
            encoder.set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel)?;
            encoder.set(kVTCompressionPropertyKey_ExpectedFrameRate, &CFNumber::new_i32(FPS))?;
            encoder.set(kVTCompressionPropertyKey_MaxKeyFrameInterval, &CFNumber::new_i32(i32::MAX))?;
            encoder.set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)?;
            encoder.set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)?;
            encoder.set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)?;
        }
        encoder.aim(rate)?;
        unsafe { encoder.session.prepare_to_encode_frames() };
        Ok(encoder)
    }

    fn set(&self, key: &CFString, value: &CFType) -> Result<()> {
        match unsafe { VTSessionSetProperty(&self.session, key, Some(value)) } {
            0 => Ok(()),
            status => bail!("The Mac's encoder refused {key} ({status})"),
        }
    }

    fn aim(&mut self, rate: u32) -> Result<()> {
        if rate == self.rate { return Ok(()); }
        self.rate = rate;
        // Half more than the average, in bytes for each second.
        let limits = CFArray::<CFNumber>::from_retained_objects(&[CFNumber::new_i64(i64::from(rate) * 3 / 16), CFNumber::new_f64(1.)]);
        unsafe {
            self.set(kVTCompressionPropertyKey_AverageBitRate, &CFNumber::new_i32(rate as i32))?;
            self.set(kVTCompressionPropertyKey_DataRateLimits, limits.as_opaque())
        }
    }

    /// Pictures of the encoder's own size and memory, for putting several displays together.
    pub fn pool(&self) -> Option<CFRetained<CVPixelBufferPool>> {
        unsafe { self.session.pixel_buffer_pool() }
    }

    /// Answers through `tell`, later and from another thread.
    pub fn encode(&mut self, image: &CVPixelBuffer, at: i64, ask: Ask, tell: Tell) -> Result<()> {
        self.aim(ask.rate)?;
        self.last = at.max(self.last + 1);
        let at = self.last;
        let key = ask.key.then(|| unsafe {
            CFDictionary::<CFString, CFType>::from_slices(&[kVTEncodeFrameOptionKey_ForceKeyFrame], &[CFBoolean::new(true)])
        });
        let done = RcBlock::new(move |status: i32, _: VTEncodeInfoFlags, sample: *mut CMSampleBuffer| {
            let picture = (status == 0).then(|| unsafe { sample.as_ref() }).flatten().and_then(annex_b);
            tell(Shot::Picture(picture.map(|(key, data)| Picture { key, at: at as u64, data })));
        });
        let status = unsafe {
            self.session.encode_frame_with_output_handler(
                image, CMTime::new(at, MICROS), kCMTimeInvalid, key.as_ref().map(|k| k.as_opaque()), null_mut(), RcBlock::as_ptr(&done),
            )
        };
        if status != 0 { bail!("The Mac's encoder failed ({status})"); }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { self.session.invalidate() };
    }
}

const START: [u8; 4] = [0, 0, 0, 1];

/// Whether it is a key frame, and its bytes with SPS and PPS before each of those.
fn annex_b(sample: &CMSampleBuffer) -> Option<(bool, Vec<u8>)> {
    unsafe {
        let key = !sample.sample_attachments_array(false)
            .and_then(|all| all.cast_unchecked::<CFDictionary<CFString, CFBoolean>>().get(0))
            .and_then(|about| about.get(kCMSampleAttachmentKey_NotSync))
            .is_some_and(|not| not.as_bool());
        let mut out = Vec::new();
        if key {
            let format = sample.format_description()?;
            for set in 0..2 {
                let (mut bytes, mut len) = (std::ptr::null(), 0);
                let status = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&format, set, &mut bytes, &mut len, null_mut(), null_mut());
                if status != 0 || bytes.is_null() { return None; }
                out.extend_from_slice(&START);
                let bytes = std::slice::from_raw_parts(bytes, len);
                match in_order(bytes).filter(|_| set == 0) {
                    Some(sps) => out.extend(sps),
                    None => out.extend_from_slice(bytes),
                }
            }
        }
        let block = sample.data_buffer()?;
        let from = out.len();
        out.resize(from + block.data_length(), 0);
        if block.copy_data_bytes(0, out.len() - from, NonNull::new(out[from..].as_mut_ptr().cast())?) != 0 { return None; }
        start_codes(&mut out[from..])?;
        Some((key, out))
    }
}

/// Replaces each part's length, four bytes in what VideoToolbox makes, with a start code.
fn start_codes(mut data: &mut [u8]) -> Option<()> {
    while !data.is_empty() {
        let len = u32::from_be_bytes(*data.first_chunk::<4>()?) as usize;
        data[..4].copy_from_slice(&START);
        data = data.get_mut(4 + len..)?;
    }
    Some(())
}

struct Bits<'a> { data: &'a [u8], at: usize }

impl Bits<'_> {
    fn one(&mut self) -> Option<u32> {
        let bit = self.data.get(self.at / 8)? >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(bit.into())
    }

    fn take(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |all, _| Some(all << 1 | self.one()?))
    }

    /// An Exp-Golomb number.
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.one()? == 0 { zeros += 1; }
        (zeros < 32).then_some(())?;
        Some((1 << zeros) - 1 + self.take(zeros)?)
    }
}

/// Adds to an SPS that no picture comes out of order. Without that, some phones hold pictures back
/// to put them in order. `None` when it isn't the kind VideoToolbox makes here, or says so already.
fn in_order(sps: &[u8]) -> Option<Vec<u8>> {
    let mut raw = Vec::new();
    for &byte in sps {
        if !(byte == 3 && raw.ends_with(&[0, 0])) { raw.push(byte); }
    }
    if raw.get(1) != Some(&66) { return None; }
    let mut bits = Bits { data: &raw, at: 32 };
    bits.number()?;
    bits.number()?;
    if bits.number()? != 0 { return None; }
    bits.number()?;
    let references = bits.number()?;
    bits.one()?;
    bits.number()?;
    bits.number()?;
    if bits.take(2)? & 2 == 0 { return None; }
    if bits.one()? == 1 { for _ in 0..4 { bits.number()?; } }
    if bits.one()? == 0 { return None; }
    if bits.one()? == 1 && bits.take(8)? == 255 { bits.take(32)?; }
    if bits.one()? == 1 { bits.one()?; }
    if bits.one()? == 1 {
        bits.take(4)?;
        if bits.one()? == 1 { bits.take(24)?; }
    }
    if bits.one()? == 1 { bits.number()?; bits.number()?; }
    if bits.one()? == 1 { bits.take(32)?; bits.take(32)?; bits.one()?; }
    // Neither of the two buffer models, then one more flag before the one that is missing.
    if bits.take(2)? != 0 { return None; }
    bits.one()?;
    let end = bits.at;
    if bits.one()? == 1 { return None; }

    let mut out: Vec<bool> = (0..end).map(|at| raw[at / 8] >> (7 - at % 8) & 1 == 1).collect();
    let mut number = |value: u32| {
        let len = (value + 1).ilog2();
        out.extend((0..len).map(|_| false).chain((0..=len).rev().map(|bit| (value + 1) >> bit & 1 == 1)));
    };
    // The flag itself and "motion vectors may point outside", which both read as a 0 number.
    for value in [0, 0, 0, 0, 11, 11, 0, references.max(1), 0] { number(value); }
    out.resize(out.len().next_multiple_of(8), false);

    let mut sps = Vec::new();
    let mut zeros = 0;
    for byte in out.chunks(8).map(|bits| bits.iter().fold(0u8, |all, &bit| all << 1 | u8::from(bit))) {
        if zeros == 2 && byte <= 3 { sps.push(3); zeros = 0; }
        sps.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    Some(sps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn lengths_become_start_codes() {
        let mut data = [&[0, 0, 0, 2, 9, 9][..], &[0, 0, 0, 1, 7]].concat();
        start_codes(&mut data).unwrap();
        assert_eq!(data, [&START[..], &[9, 9], &START, &[7]].concat());
        assert!(start_codes(&mut [0, 0, 0, 9, 1]).is_none() && start_codes(&mut [0, 0]).is_none());
    }

    #[test]
    fn a_picture_comes_at_once_and_says_that_none_is_out_of_order() {
        let (w, h) = (1280, 720);
        // Virtual Macs have no video hardware.
        let Ok(mut encoder) = Encoder::new(w, h, 4_000_000) else { return eprintln!("skipped, no hardware encoder") };
        let (tx, rx) = mpsc::channel();
        let tell: Tell = Arc::new(move |shot| { let _ = tx.send(shot); });
        let mut image = null_mut();
        unsafe { CVPixelBufferPool::create_pixel_buffer(None, &encoder.pool().unwrap(), NonNull::from(&mut image)) };
        let image = unsafe { CFRetained::from_raw(NonNull::new(image).unwrap()) };
        let mut last = 0;
        for (n, key) in [(0, false), (1, false), (2, true), (3, false)] {
            // The clock may stand still between two.
            encoder.encode(&image, 1000, Ask { key, again: false, rate: 4_000_000 - n }, Arc::clone(&tell)).unwrap();
            let Ok(Shot::Picture(Some(picture))) = rx.recv_timeout(Duration::from_secs(2)) else { panic!("no picture {n}") };
            assert_eq!(picture.key, key || n == 0);
            assert!(picture.at > last);
            last = picture.at;
            assert!(picture.data.starts_with(&START));
            if picture.key {
                assert_eq!(picture.data[4..7], [0x27, 66, 0xc0], "Constrained Baseline first");
                let end = picture.data[4..].windows(4).position(|w| w == START).unwrap();
                assert_eq!(in_order(&picture.data[4..4 + end]), None, "it was added");
            }
        }
    }
}
