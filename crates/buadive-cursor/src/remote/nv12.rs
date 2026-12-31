//! Pictures in the colours encoders take: NV12 of BT.709, not of the full range.

/// Rows of pixels in memory, four bytes each: blue, green, red and one more.
pub(super) struct Pixels<'a> {
    data: &'a [u8],
    /// As it is looked at, not as it lies in memory.
    w: usize,
    h: usize,
    /// Bytes to the top left pixel, and from one to the next on its right and below.
    first: isize,
    right: isize,
    down: isize,
}

impl<'a> Pixels<'a> {
    /// `w` and `h` are as they lie in memory. `turns` says how often it has to be turned right, by a
    /// quarter each time, to stand upright.
    pub fn new(data: &'a [u8], line: usize, w: usize, h: usize, turns: u8) -> Self {
        assert!(w > 0 && h > 0 && line >= w * 4 && data.len() >= line * (h - 1) + w * 4);
        let (x, y) = (4, line as isize);
        let (last_x, last_y) = (x * (w as isize - 1), y * (h as isize - 1));
        let (w, h, first, right, down) = match turns % 4 {
            0 => (w, h, 0, x, y),
            1 => (h, w, last_y, -y, x),
            2 => (w, h, last_x + last_y, -x, -y),
            _ => (h, w, last_x, y, -x),
        };
        Self { data, w, h, first, right, down }
    }

    fn at(&self, x: usize, y: usize) -> [u8; 4] {
        let at = (self.first + x as isize * self.right + y as isize * self.down) as usize;
        self.data[at..at + 4].try_into().expect("four")
    }

    fn row(&self, y: usize, out: &mut [[u8; 4]]) {
        if self.right == 4 {
            let from = (self.first + y as isize * self.down) as usize;
            out.as_flattened_mut().copy_from_slice(&self.data[from..from + self.w * 4]);
        } else {
            for (x, out) in out.iter_mut().enumerate() { *out = self.at(x, y); }
        }
    }
}

/// How often a picture may be halved before it is scaled the rest of the way.
pub(super) fn halvings((w, h): (usize, usize), to: (usize, usize)) -> u32 {
    (0..).take_while(|&n| w >> n >= to.0.max(1) && h >> n >= to.1.max(1)).last().unwrap_or(0)
}

/// The first of up to three pixels that become one, and how much of each, 256 in all.
type Mix = (usize, [u32; 3]);

/// For sizes of more than half of `from`: each pixel is all that it covers.
fn mixes(from: usize, to: usize) -> Vec<Mix> {
    (0..to).map(|n| {
        let (start, end) = (n * from, (n + 1) * from);
        let first = start / to;
        let covered = [0, 1, 2].map(|k| end.min((first + k + 1) * to).saturating_sub(start.max((first + k) * to)));
        let all: usize = covered.iter().sum();
        let mut parts = covered.map(|c| (c * 256 / all) as u32);
        let most = (0..3).max_by_key(|&k| parts[k]).expect("three");
        parts[most] += 256 - parts.iter().sum::<u32>();
        (first, parts)
    }).collect()
}

/// Rows of the picture in its new size. Keeps those it needs more than once.
struct Rows<'a> {
    from: &'a Pixels<'a>,
    /// `None` when the size stays.
    mixes: Option<(&'a [Mix], &'a [Mix])>,
    full: Vec<[u8; 4]>,
    kept: [(usize, Vec<[u16; 4]>); 3],
}

impl<'a> Rows<'a> {
    fn new(from: &'a Pixels<'a>, mixes: Option<(&'a [Mix], &'a [Mix])>) -> Self {
        Self { from, mixes, full: vec![[0; 4]; from.w], kept: Default::default() }
    }

    fn row(&mut self, y: usize, out: &mut [[u8; 4]]) {
        let Some((across, down)) = self.mixes else { return self.from.row(y, out) };
        let (first, parts) = down[y];
        let last = self.from.h - 1;
        for y in (first..first + 3).map(|y| y.min(last)) {
            let (kept, narrow) = &mut self.kept[y % 3];
            if *kept == y && !narrow.is_empty() { continue; }
            *kept = y;
            self.from.row(y, &mut self.full);
            narrow.clear();
            let full = &self.full;
            narrow.extend(across.iter().map(|&(first, parts)| {
                let [a, b, c] = [0, 1, 2].map(|k| full[(first + k).min(full.len() - 1)]);
                std::array::from_fn(|i| (u32::from(a[i]) * parts[0] + u32::from(b[i]) * parts[1] + u32::from(c[i]) * parts[2]) as u16)
            }));
        }
        let [a, b, c] = [0, 1, 2].map(|k| &self.kept[(first + k).min(last) % 3].1[..]);
        for (((out, a), b), c) in out.iter_mut().zip(a).zip(b).zip(c) {
            for i in 0..3 {
                out[i] = ((u32::from(a[i]) * parts[0] + u32::from(b[i]) * parts[1] + u32::from(c[i]) * parts[2] + (1 << 15)) >> 16) as u8;
            }
        }
    }
}

/// Out of 65536, for blue, green and red. White is 235 and black 16, colours go from 16 to 240.
const Y: [i32; 3] = [4064, 40254, 11966];
const U: [i32; 3] = [28784, -22189, -6595];
const V: [i32; 3] = [-2639, -26145, 28784];

fn mix(pixel: [i32; 3], with: [i32; 3]) -> i32 {
    pixel[0] * with[0] + pixel[1] * with[1] + pixel[2] * with[2]
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Nv12 {
    pub w: usize,
    pub h: usize,
    /// One byte of brightness for each pixel, then two of colour for every four.
    pub data: Vec<u8>,
}

impl Nv12 {
    /// Both sizes have to be even.
    pub fn black(w: usize, h: usize) -> Self {
        assert!(w % 2 == 0 && h % 2 == 0);
        let mut data = vec![16; w * h];
        data.resize(w * h * 3 / 2, 128);
        Self { w, h, data }
    }

    /// Fills it with `from`, scaled to its size.
    pub fn draw(&mut self, from: &Pixels) {
        let (w, h) = (self.w, self.h);
        let across_down = ((from.w, from.h) != (w, h)).then(|| (mixes(from.w, w), mixes(from.h, h)));
        let mixes = across_down.as_ref().map(|(across, down)| (&across[..], &down[..]));
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
        let pairs = (h / 2).div_ceil(threads);
        let (light, colour) = self.data.split_at_mut(w * h);
        std::thread::scope(|scope| {
            for (n, (light, colour)) in light.chunks_mut(pairs * 2 * w).zip(colour.chunks_mut(pairs * w)).enumerate() {
                scope.spawn(move || convert(Rows::new(from, mixes), n * pairs * 2, w, light, colour));
            }
        });
    }

    /// Puts `part` where its corner is at `x`, `y`, both even. What doesn't fit is left out.
    pub fn put(&mut self, part: &Nv12, x: usize, y: usize) {
        let wide = part.w.min(self.w.saturating_sub(x));
        let high = part.h.min(self.h.saturating_sub(y));
        let mut copy = |from: usize, to: usize| self.data[to..to + wide].copy_from_slice(&part.data[from..from + wide]);
        for row in 0..high { copy(row * part.w, (y + row) * self.w + x); }
        for row in 0..high / 2 { copy((part.h + row) * part.w, (self.h + y / 2 + row) * self.w + x); }
    }
}

/// `y` is the first row, and as many follow as there is room for.
fn convert(mut rows: Rows, y: usize, w: usize, light: &mut [u8], colour: &mut [u8]) {
    let mut two = [vec![[0; 4]; w], vec![[0; 4]; w]];
    for (n, (light, colour)) in light.chunks_mut(w * 2).zip(colour.chunks_mut(w)).enumerate() {
        for (k, light) in light.chunks_mut(w).enumerate() {
            rows.row(y + n * 2 + k, &mut two[k]);
            for (light, &[b, g, r, _]) in light.iter_mut().zip(&two[k]) {
                *light = ((mix([b, g, r].map(i32::from), Y) + (16 << 16) + (1 << 15)) >> 16) as u8;
            }
        }
        let (upper, _) = two[0].as_chunks::<2>();
        let (lower, _) = two[1].as_chunks::<2>();
        for ((colour, [a, b]), [c, d]) in colour.as_chunks_mut::<2>().0.iter_mut().zip(upper).zip(lower) {
            let four: [i32; 3] = std::array::from_fn(|i| [a, b, c, d].map(|pixel| i32::from(pixel[i])).iter().sum());
            *colour = [U, V].map(|with| ((mix(four, with) + (128 << 18) + (1 << 17)) >> 18) as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: usize, h: usize, line: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) -> Vec<u8> {
        let mut data = vec![77; line * h];
        for y in 0..h {
            for x in 0..w { data[y * line + x * 4..][..3].copy_from_slice(&pixel(x, y)); }
        }
        data
    }

    fn colour(b: u8, g: u8, r: u8) -> [u8; 3] {
        let mut out = Nv12::black(2, 2);
        out.draw(&Pixels::new(&picture(2, 2, 8, |_, _| [b, g, r]), 8, 2, 2, 0));
        assert!(out.data[..4].iter().all(|&y| y == out.data[0]));
        [out.data[0], out.data[4], out.data[5]]
    }

    #[test]
    fn colours_are_those_of_bt_709() {
        // From the table for the full colours in Rec. ITU-R BT.709.
        assert_eq!(colour(0, 0, 0), [16, 128, 128]);
        assert_eq!(colour(255, 255, 255), [235, 128, 128]);
        assert_eq!(colour(0, 0, 255), [63, 102, 240]);
        assert_eq!(colour(0, 255, 0), [173, 42, 26]);
        assert_eq!(colour(255, 0, 0), [32, 240, 118]);
        for grey in 0..=255 { assert_eq!(colour(grey, grey, grey)[1..], [128, 128]); }
        for with in [U, V] { assert_eq!(with.iter().sum::<i32>(), 0); }
        for n in 0..=255u8 {
            let [b, g, r] = [n, n.wrapping_mul(7), n.wrapping_mul(31)];
            let [fb, fg, fr] = [b, g, r].map(|c| f64::from(c) / 255.);
            let y = 0.2126 * fr + 0.7152 * fg + 0.0722 * fb;
            let exact = [16. + 219. * y, 128. + 224. * (fb - y) / 1.8556, 128. + 224. * (fr - y) / 1.5748];
            for (got, exact) in colour(b, g, r).into_iter().zip(exact) { assert!((f64::from(got) - exact).abs() < 0.51, "{b} {g} {r}: {got} {exact}"); }
        }
    }

    #[test]
    fn every_way_a_display_is_turned_ends_upright() {
        // Two by three pixels as they are seen, with 1 to 6 in green, and how they then lie in memory.
        for (turns, w, lies) in [(0, 2, [1, 2, 3, 4, 5, 6]), (1, 3, [2, 4, 6, 1, 3, 5]), (2, 2, [6, 5, 4, 3, 2, 1]), (3, 3, [5, 3, 1, 6, 4, 2])] {
            let data = picture(w, 6 / w, 20, |x, y| [0, lies[y * w + x], 0]);
            let pixels = Pixels::new(&data, 20, w, 6 / w, turns);
            assert_eq!((pixels.w, pixels.h), (2, 3));
            let mut seen = Vec::new();
            for y in 0..3 {
                let mut row = [[0; 4]; 2];
                pixels.row(y, &mut row);
                seen.extend(row.map(|p| p[1]));
            }
            assert_eq!(seen, [1, 2, 3, 4, 5, 6], "{turns}");
        }
    }

    #[test]
    fn a_smaller_picture_has_a_share_of_every_pixel() {
        assert_eq!(mixes(3, 2), [(0, [171, 85, 0]), (1, [85, 171, 0])]);
        assert_eq!(mixes(4, 2), [(0, [128, 128, 0]), (2, [128, 128, 0])]);
        assert_eq!(mixes(2, 2), [(0, [256, 0, 0]), (1, [256, 0, 0])]);
        for (from, to) in [(2560, 1920), (3839, 1920), (1366, 1364), (1365, 1366), (1080, 608)] {
            let mixes = mixes(from, to);
            assert!(mixes.iter().all(|m| m.1.iter().sum::<u32>() == 256 && m.0 < from), "{from} to {to}");
        }
        // A line of one pixel gets thinner but doesn't go.
        let data = picture(1000, 6, 4000, |x, _| if x % 100 == 50 { [255; 3] } else { [0; 3] });
        let mut out = Nv12::black(600, 4);
        out.draw(&Pixels::new(&data, 4000, 1000, 6, 0));
        let light: Vec<u8> = out.data[600..1200].iter().map(|y| y - 16).collect();
        for part in light.chunks(60) { assert!((125..140).contains(&part.iter().map(|&y| u32::from(y)).sum::<u32>()), "{part:?}"); }
    }

    #[test]
    fn a_large_picture_is_the_same_in_every_band() {
        let mut out = Nv12::black(1280, 722);
        out.draw(&Pixels::new(&picture(1920, 1083, 7700, |_, y| [(y / 5) as u8; 3]), 7700, 1920, 1083, 0));
        let light = &out.data[..1280 * 722];
        assert!(light.chunks(1280).all(|row| row.iter().all(|&y| y == row[0])));
        assert!(light.chunks(1280).zip(light.chunks(1280).skip(1)).all(|(a, b)| b[0] - a[0] <= 1));
        assert!(out.data[1280 * 722..].iter().all(|&c| c == 128));
    }

    #[test]
    fn halves_stop_before_it_gets_too_small() {
        assert_eq!(halvings((3840, 2160), (1920, 1080)), 1);
        assert_eq!(halvings((3840, 2160), (1922, 1080)), 0);
        assert_eq!(halvings((3840, 2160), (640, 360)), 2);
        assert_eq!(halvings((1366, 768), (1366, 768)), 0);
        assert_eq!(halvings((1365, 767), (1366, 768)), 0, "rounded up");
    }

    #[test]
    fn several_displays_share_a_picture() {
        let mut all = Nv12::black(6, 4);
        let part = Nv12 { w: 2, h: 2, data: vec![1, 2, 3, 4, 5, 6] };
        all.put(&part, 4, 2);
        all.put(&part, 0, 0);
        assert_eq!(all.data, [
            1, 2, 16, 16, 16, 16, 3, 4, 16, 16, 16, 16, 16, 16, 16, 16, 1, 2, 16, 16, 16, 16, 3, 4, //
            5, 6, 128, 128, 128, 128, 128, 128, 128, 128, 5, 6,
        ]);
        all.put(&part, 6, 0);
        all.put(&Nv12 { w: 4, h: 6, data: vec![9; 36] }, 4, 2);
        assert_eq!((&all.data[16..18], &all.data[34..]), (&[9, 9][..], &[9, 9][..]));
    }
}
