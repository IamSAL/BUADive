//! What the encoder says about its pictures, made clearer for phones.
#![cfg_attr(windows, allow(dead_code, reason = "until the Windows encoder uses it"))]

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
pub(super) fn in_order(sps: &[u8]) -> Option<Vec<u8>> {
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
