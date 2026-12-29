//! Reads fonts whose characters are pictures (PK files), as Metafont and `gftopk` make them, and
//! turns the edges of their dots into outlines.

use std::collections::BTreeMap;

use read_fonts::model::glyph::outline::PathSink;

/// Bytes at the start of a PK file: the command `pre` and the version.
const MAGIC: [u8; 2] = [247, 89];

/// Dots that the characters of one font may have together.
const MAX_DOTS: usize = 1 << 26;

/// Repeat counts inside repeat counts. The format allows none.
const MAX_REPEATS: usize = 1;

/// Fraction in fixed point, by which TeX measures sizes.
const FIX: f32 = 1_048_576.0;

/// Font of pictures.
#[derive(Debug)]
pub(crate) struct PkFont {
    /// Dots per em.
    pub(crate) dots_per_em: f32,
    /// Characters by code. Only codes up to 255 are kept.
    pub(crate) characters: BTreeMap<u8, Picture>,
}

/// One character.
#[derive(Debug, PartialEq)]
pub(crate) struct Picture {
    /// Width that the text moves on by, in em.
    pub(crate) advance: f32,
    width: usize,
    height: usize,
    /// Position of the reference dot, whose lower left corner is the origin, from the upper left.
    left: i32,
    top: i32,
    /// Rows from the top. `true` is black.
    dots: Vec<bool>,
}

pub(crate) fn is_pk(data: &[u8]) -> bool {
    data.starts_with(&MAGIC)
}

impl PkFont {
    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let mut reader = Reader(data.strip_prefix(&MAGIC)?);
        let comment = reader.byte()?;
        reader.take(usize::from(comment))?;
        let design_size = reader.int(4)? as f32 / FIX;
        reader.take(4)?;
        let dots_per_point = reader.int(4)? as f32 / 65536.0;
        reader.take(4)?;
        let dots_per_em = design_size * dots_per_point;
        if !(1.0..=65536.0).contains(&dots_per_em) {
            return None;
        }

        let mut characters = BTreeMap::new();
        let mut dots_left = MAX_DOTS;
        loop {
            match reader.byte()? {
                flag @ 0..=239 => {
                    let (code, picture) = reader.character(flag, &mut dots_left)?;
                    if let Ok(code) = u8::try_from(code) {
                        characters.insert(code, picture);
                    }
                }
                command @ 240..=243 => {
                    let length = reader.int(usize::from(command - 239))?;
                    reader.take(length as usize)?;
                }
                244 => {
                    reader.take(4)?;
                }
                245 => break,
                246 => {}
                _ => return None,
            }
        }
        Some(Self {
            dots_per_em,
            characters,
        })
    }
}

impl Picture {
    /// Draws the edges between black and white, where one dot is `scale` long.
    pub(crate) fn draw(&self, scale: f32, pen: &mut impl PathSink) {
        const RIGHT: u8 = 1;
        const UP: u8 = 2;
        const LEFT: u8 = 4;
        const DOWN: u8 = 8;
        if self.dots.is_empty() {
            return;
        }
        let is_black = |x: Option<usize>, y: Option<usize>| {
            matches!((x, y), (Some(x), Some(y))
                if x < self.width && y < self.height && self.dots[y * self.width + x])
        };
        // The edges that leave each corner between the dots, with black on their left.
        let stride = self.width + 1;
        let mut edges = vec![0u8; stride * (self.height + 1)];
        for y in 0..self.height {
            for x in (0..self.width).filter(|x| is_black(Some(*x), Some(y))) {
                let corner = y * stride + x;
                if !is_black(Some(x), y.checked_sub(1)) {
                    edges[corner + 1] |= LEFT;
                }
                if !is_black(Some(x), Some(y + 1)) {
                    edges[corner + stride] |= RIGHT;
                }
                if !is_black(x.checked_sub(1), Some(y)) {
                    edges[corner] |= DOWN;
                }
                if !is_black(Some(x + 1), Some(y)) {
                    edges[corner + stride + 1] |= UP;
                }
            }
        }
        let point = |corner: usize| {
            let x = (corner % stride) as f32 - self.left as f32;
            let y = self.top as f32 + 1.0 - (corner / stride) as f32;
            (x * scale, y * scale)
        };
        for start in 0..edges.len() {
            while edges[start] != 0 {
                let mut corner = start;
                let mut direction = 0;
                // As many edges enter a corner as leave it, so this returns to the start.
                while edges[corner] != 0 {
                    let next = 1 << edges[corner].trailing_zeros();
                    edges[corner] &= !next;
                    if next != direction {
                        let (x, y) = point(corner);
                        if direction == 0 {
                            pen.move_to(x, y);
                        } else {
                            pen.line_to(x, y);
                        }
                        direction = next;
                    }
                    corner = match next {
                        RIGHT => corner + 1,
                        UP => corner - stride,
                        LEFT => corner - 1,
                        _ => corner + stride,
                    };
                }
                pen.close();
            }
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    /// Reads an unsigned number of up to four bytes.
    fn int(&mut self, size: usize) -> Option<u32> {
        let bytes = self.take(size)?;
        Some(
            bytes
                .iter()
                .fold(0, |sum, byte| sum << 8 | u32::from(*byte)),
        )
    }

    fn signed(&mut self, size: usize) -> Option<i32> {
        let unused = 32 - 8 * size as u32;
        Some((self.int(size)? << unused).cast_signed() >> unused)
    }

    fn character(&mut self, flag: u8, dots_left: &mut usize) -> Option<(u32, Picture)> {
        let high = u32::from(flag & 3);
        // The sizes of: the length, the code and the width; the horizontal step; other numbers.
        let (length, code, metric, step, size) = match flag & 7 {
            0..=3 => (high << 8 | self.int(1)?, self.int(1)?, 3, 1, 1),
            7 => (self.int(4)?, self.int(4)?, 4, 8, 4),
            _ => (high << 16 | self.int(2)?, self.int(1)?, 3, 2, 2),
        };
        let mut packet = Reader(self.take(length as usize)?);
        let advance = packet.signed(metric)? as f32 / FIX;
        packet.take(step)?;
        let width = packet.int(size)? as usize;
        let height = packet.int(size)? as usize;
        let left = packet.signed(size)?;
        let top = packet.signed(size)?;
        let count = width.checked_mul(height)?;
        *dots_left = dots_left.checked_sub(count)?;
        let dots = match flag >> 4 {
            14 => {
                let bytes = packet.take(count.div_ceil(8))?;
                let bit = |index: usize| bytes[index / 8] & 0x80 >> (index % 8) != 0;
                (0..count).map(bit).collect()
            }
            dynamic => Runs {
                bytes: packet.0,
                position: 0,
                dynamic: usize::from(dynamic),
                repeat: 0,
            }
            .dots(width, count, flag & 8 != 0)?,
        };
        let picture = Picture {
            advance,
            width,
            height,
            left,
            top,
            dots,
        };
        Some((code, picture))
    }
}

/// Lengths of the black and white runs of a character, packed into half bytes.
struct Runs<'a> {
    bytes: &'a [u8],
    position: usize,
    /// Largest number that takes one half byte.
    dynamic: usize,
    /// How often the current row comes again.
    repeat: usize,
}

impl Runs<'_> {
    fn dots(&mut self, width: usize, count: usize, starts_black: bool) -> Option<Vec<bool>> {
        let mut dots = Vec::with_capacity(count);
        let mut is_black = starts_black;
        while dots.len() < count {
            let mut run = self.number(0)?;
            while run > 0 && dots.len() < count {
                let row_left = width - dots.len() % width;
                dots.extend(std::iter::repeat_n(is_black, run.min(row_left)));
                run -= run.min(row_left);
                if dots.len() % width == 0 {
                    let rows_left = (count - dots.len()) / width;
                    for _ in 0..std::mem::take(&mut self.repeat).min(rows_left) {
                        dots.extend_from_within(dots.len() - width..);
                    }
                }
            }
            is_black = !is_black;
        }
        Some(dots)
    }

    fn half_byte(&mut self) -> Option<usize> {
        let byte = *self.bytes.get(self.position / 2)?;
        let shift = if self.position.is_multiple_of(2) {
            4
        } else {
            0
        };
        self.position += 1;
        Some(usize::from(byte >> shift & 15))
    }

    fn number(&mut self, repeats: usize) -> Option<usize> {
        let dynamic = self.dynamic;
        match self.half_byte()? {
            0 => {
                let mut zeros = 1;
                let mut value = self.half_byte()?;
                while value == 0 {
                    zeros += 1;
                    value = self.half_byte()?;
                }
                for _ in 0..zeros {
                    value = value * 16 + self.half_byte()?;
                    // No run is longer than a whole picture.
                    if value > MAX_DOTS {
                        return None;
                    }
                }
                (value + dynamic + (13usize.checked_sub(dynamic)?) * 16).checked_sub(15)
            }
            value if value <= dynamic => Some(value),
            value @ ..14 => Some((value - dynamic - 1) * 16 + self.half_byte()? + dynamic + 1),
            _ if repeats == MAX_REPEATS => None,
            value => {
                self.repeat = if value == 14 {
                    self.number(repeats + 1)?
                } else {
                    1
                };
                self.number(repeats + 1)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font of 10 pt with 10 dots per point, with one character of the given flag and raster.
    fn font(flag: u8, size: [u8; 4], raster: &[u8]) -> Vec<u8> {
        let mut data = vec![247, 89, 1, b'x'];
        data.extend((10u32 << 20).to_be_bytes());
        data.extend([0; 4]);
        data.extend((10u32 << 16).to_be_bytes());
        data.extend([0; 4]);
        data.extend([240, 2, 1, 2]);
        data.extend([flag, 8 + raster.len() as u8, b'A', 8, 0, 0, 50]);
        data.extend(size);
        data.extend(raster);
        data.extend([245, 246, 246]);
        data
    }

    fn rows(font: &PkFont) -> Vec<String> {
        let picture = &font.characters[&b'A'];
        let dot = |dot: &bool| if *dot { '#' } else { '.' };
        let rows = picture.dots.chunks(picture.width);
        rows.map(|row| row.iter().map(dot).collect()).collect()
    }

    #[derive(Default)]
    struct Lines(Vec<Vec<(f32, f32)>>);

    impl PathSink for Lines {
        fn move_to(&mut self, x: f32, y: f32) {
            self.0.push(vec![(x, y)]);
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.0.last_mut().unwrap().push((x, y));
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        fn close(&mut self) {}
    }

    #[test]
    fn pictures_in_bits_become_outlines_with_holes() {
        // A ring, three dots wide and high, whose lower left dot is at the origin.
        let font = PkFont::parse(&font(0xE0, [3, 3, 0, 2], &[0b1111_0111, 0x80])).unwrap();
        assert_eq!(font.dots_per_em, 100.0);
        assert_eq!(font.characters[&b'A'].advance, 0.5);
        assert_eq!(rows(&font), ["###", "#.#", "###"]);
        let mut lines = Lines::default();
        font.characters[&b'A'].draw(1.0, &mut lines);
        assert_eq!(
            lines.0,
            [
                vec![(0.0, 3.0), (0.0, 0.0), (3.0, 0.0), (3.0, 3.0)],
                vec![(1.0, 2.0), (2.0, 2.0), (2.0, 1.0), (1.0, 1.0)],
            ]
        );
    }

    #[test]
    fn runs_and_repeated_rows_are_unpacked() {
        // 1 black, repeat the row twice, 2 white, 13 black that end the last row.
        let font = PkFont::parse(&font(0xC8, [4, 6, 0, 5], &[0x1E, 0x23, 0xC0])).unwrap();
        assert_eq!(
            rows(&font),
            ["#...", "#...", "#...", "####", "####", "####"]
        );
        // The longer forms of numbers, with 2 as the largest short one: 2 + 1, 19, and 256 or more.
        let runs = |bytes: &[u8]| {
            let mut runs = Runs {
                bytes,
                position: 0,
                dynamic: 2,
                repeat: 0,
            };
            runs.number(0)
        };
        assert_eq!(runs(&[0x30]), Some(3));
        assert_eq!(runs(&[0x40]), Some(19));
        assert_eq!(runs(&[0x01, 0x00]), Some(16 - 15 + 11 * 16 + 2));
        assert_eq!(runs(&[0xFF, 0x10]), None);
        assert_eq!(runs(&[0x00]), None);
        assert_eq!(
            runs(&[0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
            None
        );
    }

    #[test]
    fn damaged_files_are_rejected() {
        let whole = font(0xE0, [3, 3, 0, 2], &[0xFF, 0x80]);
        assert!(PkFont::parse(&whole).is_some());
        for end in 0..whole.len() - 2 {
            assert!(PkFont::parse(&whole[..end]).is_none(), "{end}");
        }
        assert!(PkFont::parse(&font(0xC0, [255, 255, 0, 0], &[0x11])).is_none());
        // The first row again, as often as the format can say, though there is only one more.
        let endless = [0xE0, 0x00, 0x00, 0x1F, 0xFF, 0xFF, 0x11];
        assert!(PkFont::parse(&font(0xC8, [1, 2, 0, 0], &endless)).is_some());
        // A character without dots, such as a space.
        let empty = PkFont::parse(&font(0xE0, [0, 0, 0, 0], &[])).unwrap();
        let mut lines = Lines::default();
        empty.characters[&b'A'].draw(1.0, &mut lines);
        assert!(lines.0.is_empty());
    }
}
