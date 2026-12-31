//! One picture as Windows' encoders write it, in the shape phones get it.
use super::sps::in_order;

const START: [u8; 4] = [0, 0, 0, 1];
const KEY: u8 = 5;
const SPS: u8 = 7;
const PPS: u8 = 8;

/// The parts between the start codes, which have three or four bytes.
fn parts(data: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut from = None;
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at..at + 3] != START[1..] { at += 1; continue; }
        if let Some(from) = from { parts.push(&data[from..at]); }
        at += 3;
        from = Some(at);
    }
    if let Some(from) = from { parts.push(&data[from..]); }
    // A part never ends with 0, that belongs to the next start code or fills up.
    parts.iter().map(|part| &part[..part.iter().rposition(|&b| b != 0).map_or(0, |last| last + 1)]).filter(|p| !p.is_empty()).collect()
}

fn kind(part: &[u8]) -> u8 {
    part[0] & 31
}

/// Whether it is a key frame, and its bytes with SPS and PPS first in each of those. They come from
/// `header` when the encoder keeps them out of the picture. Nothing else a decoder can do without stays.
pub(super) fn picture(data: &[u8], header: &[u8]) -> Option<(bool, Vec<u8>)> {
    let (data, header) = (parts(data), parts(header));
    let slices: Vec<&[u8]> = data.iter().copied().filter(|p| (1..=KEY).contains(&kind(p))).collect();
    let key = kind(slices.first()?) == KEY;
    let mut out = Vec::with_capacity(data.iter().map(|p| p.len() + 4).sum::<usize>() + 100);
    let mut add = |part: &[u8]| {
        out.extend(START);
        out.extend_from_slice(part);
    };
    if key {
        for wanted in [SPS, PPS] {
            let from = if data.iter().any(|p| kind(p) == wanted) { &data } else { &header };
            let mut sets = from.iter().filter(|p| kind(p) == wanted).peekable();
            sets.peek()?;
            for set in sets {
                match in_order(set).filter(|_| wanted == SPS) {
                    Some(sps) => add(&sps),
                    None => add(set),
                }
            }
        }
    }
    slices.into_iter().for_each(add);
    Some((key, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: [u8; 5] = [0x67, 100, 0, 31, 9];
    const P: [u8; 3] = [0x68, 1, 2];

    fn join(parts: &[&[u8]]) -> Vec<u8> {
        parts.iter().flat_map(|p| [&START[..], p].concat()).collect()
    }

    #[test]
    fn a_key_frame_starts_with_its_sets_wherever_they_were() {
        let expected = Some((true, join(&[&S, &P, &[0x65, 7, 0, 0, 3, 1], &[0x65, 8]])));
        // With a delimiter, a message to the player, short start codes, and something to fill up.
        let inside = [
            &join(&[&[9, 16], &S, &P, &[6, 5, 1, 128]])[..], &[0, 0, 1, 0x65, 7, 0, 0, 3, 1], &[0, 0, 0, 0, 1, 0x65, 8, 0, 0], &join(&[&[12, 255, 255, 128]]),
        ].concat();
        assert_eq!(picture(&inside, &[]), expected);
        let apart = join(&[&[0x65, 7, 0, 0, 3, 1], &[0x65, 8]]);
        assert_eq!(picture(&apart, &join(&[&S, &P])), expected);
        assert_eq!(picture(&apart, &join(&[&S])), None, "nobody could decode it");
    }

    #[test]
    fn other_pictures_are_only_themselves() {
        assert_eq!(picture(&join(&[&[9, 48], &S, &P, &[0x41, 1], &[0x41, 2]]), &[]), Some((false, join(&[&[0x41, 1], &[0x41, 2]]))));
        for nothing in [&[][..], &[0, 0, 1], &[1, 2, 3, 4], &join(&[&S, &P])] { assert_eq!(picture(nothing, &[]), None); }
    }

    #[test]
    fn the_sps_says_that_no_picture_is_out_of_order() {
        let sps = [0x27, 0x42, 0xc0, 0x20, 0xab, 0x40, 0x28, 0x02, 0xdd, 0x35, 0x01, 0x01, 0x01, 0x02];
        let (_, out) = picture(&join(&[&sps, &P, &[0x65, 7]]), &[]).unwrap();
        assert_eq!(out, join(&[&in_order(&sps).unwrap(), &P, &[0x65, 7]]));
    }
}
