//! What the encoder says about its pictures, made clearer for phones.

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

    /// Skips the description of a buffer model.
    fn buffers(&mut self) -> Option<()> {
        let count = self.number()? + 1;
        self.take(8)?;
        for _ in 0..count { self.number()?; self.number()?; self.one()?; }
        self.take(20)?;
        Some(())
    }
}

struct Out<'a> { from: &'a [u8], bits: Vec<bool> }

impl Out<'_> {
    fn copy(&mut self, from: usize, to: usize) {
        self.bits.extend((from..to).map(|at| self.from[at / 8] >> (7 - at % 8) & 1 == 1));
    }

    fn add(&mut self, value: u32, count: u32) {
        self.bits.extend((0..count).rev().map(|bit| value >> bit & 1 == 1));
    }

    /// An Exp-Golomb number.
    fn number(&mut self, value: u32) {
        self.add(value + 1, (value + 1).ilog2() * 2 + 1);
    }
}

/// Without the 3 that keeps two zeros and a small byte from looking like a start code.
fn unescape(data: &[u8]) -> Vec<u8> {
    let (mut raw, mut zeros) = (Vec::with_capacity(data.len()), 0);
    for &byte in data {
        if byte == 3 && zeros == 2 { zeros = 0; continue; }
        raw.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    raw
}

/// That there is video, not of the full range, in the colours of BT.709.
const COLOURS: u32 = 0b1_101_0_1 << 24 | 0x01_01_01;

/// Adds to an SPS that no picture comes out of order. Without that, some phones hold pictures back
/// to put them in order. Names the colours too where that is missing or wrong, because phones guess others
/// for small pictures. `None` when it isn't the kind the encoders make here, or says all that already.
pub(super) fn in_order(sps: &[u8]) -> Option<Vec<u8>> {
    let raw = unescape(sps);
    // Baseline and Main.
    if !matches!(raw.get(1), Some(66 | 77)) { return None; }
    let mut bits = Bits { data: &raw, at: 32 };
    bits.number()?;
    bits.number()?;
    match bits.number()? {
        0 => _ = bits.number()?,
        2 => {}
        _ => return None,
    }
    let references = bits.number()?.max(1);
    bits.one()?;
    bits.number()?;
    bits.number()?;
    if bits.take(2)? & 2 == 0 { return None; }
    if bits.one()? == 1 { for _ in 0..4 { bits.number()?; } }

    let mut out = Out { from: &raw, bits: Vec::new() };
    let start = bits.at;
    if bits.one()? == 0 {
        out.copy(0, start);
        // There is more to say, but nothing about the shape of a pixel or the edges.
        out.add(0b100, 3);
        out.add(COLOURS, 30);
        out.add(0, 5);
    } else {
        if bits.one()? == 1 && bits.take(8)? == 255 { bits.take(32)?; }
        if bits.one()? == 1 { bits.one()?; }
        let colours = bits.at;
        let named = Bits { data: &raw, at: colours }.take(30) == Some(COLOURS);
        if bits.one()? == 1 {
            bits.take(4)?;
            if bits.one()? == 1 { bits.take(24)?; }
        }
        let rest = bits.at;
        if bits.one()? == 1 { bits.number()?; bits.number()?; }
        if bits.one()? == 1 { bits.take(32)?; bits.take(32)?; bits.one()?; }
        let mut modelled = false;
        for _ in 0..2 {
            if bits.one()? == 1 { bits.buffers()?; modelled = true; }
        }
        if modelled { bits.one()?; }
        bits.one()?;
        let end = bits.at;
        if bits.one()? == 1 {
            bits.one()?;
            for _ in 0..4 { bits.number()?; }
            if named && bits.number()? == 0 && bits.number()? <= references { return None; }
        }
        out.copy(0, colours);
        out.add(COLOURS, 30);
        out.copy(rest, end);
    }
    // The flag itself and "motion vectors may point outside", which both read as a 0 number, and the
    // bit after the last one.
    for value in [0, 0, 0, 0, 11, 11, 0, references, 0] { out.number(value); }
    out.bits.resize(out.bits.len().next_multiple_of(8), false);

    let mut sps = Vec::new();
    let mut zeros = 0;
    for byte in out.bits.chunks(8).map(|bits| bits.iter().fold(0u8, |all, &bit| all << 1 | u8::from(bit))) {
        if zeros == 2 && byte <= 3 { sps.push(3); zeros = 0; }
        sps.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    Some(sps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_mac_writes_only_gets_the_order() {
        let sps = [0x27, 0x42, 0xc0, 0x20, 0xab, 0x40, 0x28, 0x02, 0xdd, 0x35, 0x01, 0x01, 0x01, 0x02];
        let added = in_order(&sps).unwrap();
        assert_eq!(added, [0x27, 0x42, 0xc0, 0x20, 0xab, 0x40, 0x28, 0x02, 0xdd, 0x35, 0x01, 0x01, 0x01, 0x07, 0x8c, 0x19, 0x50]);
        assert_eq!(in_order(&added), None, "it was added");
    }

    #[test]
    fn colours_come_with_the_order_where_nothing_was_said() {
        // Baseline, 1280x720 with one reference, and then `more`.
        let sps = |more: &[(u32, u32)]| {
            let mut out = Out { from: &[], bits: Vec::new() };
            out.add(0x67_42_c0_1f, 32);
            for value in [0, 0, 2, 1] { out.number(value); }
            out.add(0, 1);
            for value in [79, 44] { out.number(value); }
            out.add(0b110, 3);
            for &(value, count) in more { out.add(value, count); }
            out.add(1, 1);
            out.bits.resize(out.bits.len().next_multiple_of(8), false);
            out.bits.chunks(8).map(|bits| bits.iter().fold(0, |all, &bit| all << 1 | u8::from(bit))).collect::<Vec<_>>()
        };
        let told = sps(&[(0b100, 3), (0b110101, 6), (0x010101, 24), (0, 5), (0b1111, 4), (12, 7), (12, 7), (1, 1), (0b010, 3)]);
        assert_eq!(in_order(&sps(&[(0, 1)])), Some(told.clone()));
        assert_eq!(in_order(&told), None);
        // Unknown, as some encoders put it, and with the order there already.
        let unknown = sps(&[(0b100, 3), (0b110101, 6), (0x020202, 24), (0, 5), (0b1111, 4), (12, 7), (12, 7), (1, 1), (0b010, 3)]);
        assert_eq!(in_order(&unknown), Some(told));
    }

    #[test]
    fn only_the_bytes_that_were_added_go() {
        assert_eq!(unescape(&[1, 0, 0, 3, 3, 0, 0, 3, 0, 0, 3, 1, 0, 3]), [1, 0, 0, 3, 0, 0, 0, 0, 1, 0, 3]);
    }

    #[test]
    fn a_buffer_model_stays() {
        // From x264, with one and Main. ffmpeg reads the result as meant.
        let sps = [
            0x67, 0x4d, 0x40, 0x1f, 0xd9, 0x00, 0xa0, 0x3d, 0xb0, 0x11, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00, 0x03,
            0x00, 0x78, 0x60, 0x40, 0x00, 0xf4, 0x24, 0x00, 0x1e, 0x84, 0xe4, 0xd3, 0x80, 0x78, 0xc1, 0x92, 0x40,
        ];
        let added = [
            0x67, 0x4d, 0x40, 0x1f, 0xd9, 0x00, 0xa0, 0x3d, 0xb0, 0x16, 0xa0, 0x20, 0x20, 0x28, 0x00, 0x00, 0x03, 0x00, 0x08,
            0x00, 0x00, 0x03, 0x03, 0xc3, 0x02, 0x00, 0x07, 0xa1, 0x20, 0x00, 0xf4, 0x27, 0x26, 0x9c, 0x03, 0xc6, 0x0c, 0x92,
        ];
        assert_eq!(in_order(&sps).as_deref(), Some(&added[..]));
        assert_eq!(in_order(&added), None);
        for end in 0..sps.len() { in_order(&sps[..end]); }
        assert_eq!(in_order(&[0x67, 100, 0, 31, 0xff]), None, "High");
    }
}
