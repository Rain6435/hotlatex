//! Looks ahead in the opcodes of an XDV page.

#![forbid(unsafe_code)]

use crate::xdv::{XDV_FLAG_COLORED, XDV_FLAG_EMBOLDEN, XDV_FLAG_EXTEND, XDV_FLAG_SLANT};

/// Contents of the specials on the rest of a page.
#[derive(Debug, Clone, Default)]
pub(crate) struct SpecialsAhead {
    pub(crate) specials: Vec<Vec<u8>>,
    /// Bytes that were read so far.
    position: usize,
}

impl SpecialsAhead {
    /// Reads `bytes` up to the end of the page. Returns `false` if the end is not there yet, and
    /// goes on where it stopped when it is called with more bytes.
    pub(crate) fn read(&mut self, bytes: &[u8], version: u8) -> bool {
        while let Some(rest) = bytes.get(self.position..) {
            let mut reader = Reader { rest };
            let Some(step) = reader.step(version) else {
                return false;
            };
            self.position = bytes.len() - reader.rest.len();
            match step {
                Step::Special(special) => self.specials.push(special.to_vec()),
                Step::Other => {}
                Step::End => return true,
            }
        }
        false
    }
}

enum Step<'a> {
    Special(&'a [u8]),
    Other,
    End,
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Passes over an opcode, or returns `None` if it is not complete.
    fn step(&mut self, version: u8) -> Option<Step<'a>> {
        let op = self.number(1)?;
        let length = match op {
            // Characters.
            0..=127 => 0,
            128..=131 => op - 127,
            133..=136 => op - 132,
            // Rules.
            132 | 137 => 8,
            // The end of the page, or something that does not belong into one.
            140 | 247..=249 => return Some(Step::End),
            // The beginning.
            139 => 44,
            // Movements.
            143..=146 => op - 142,
            148..=151 => op - 147,
            153..=156 => op - 152,
            157..=160 => op - 156,
            162..=165 => op - 161,
            167..=170 => op - 166,
            // Fonts.
            235..=238 => op - 234,
            239..=242 => {
                let length = self.number(op - 238)?;
                return Some(Step::Special(self.bytes(length)?));
            }
            243..=246 => {
                self.bytes(op - 242 + 12)?;
                self.number(1)? + self.number(1)?
            }
            // Pictures.
            251 => {
                self.bytes(27)?;
                self.number(2)?
            }
            252 => {
                self.bytes(8)?;
                let flags = self.number(2)?;
                let names = if version >= 6 { 1 } else { 3 };
                for _ in 0..names {
                    let length = self.number(1)?;
                    self.bytes(length)?;
                }
                let index = if version >= 6 { 4 } else { 0 };
                let options = [
                    XDV_FLAG_COLORED,
                    XDV_FLAG_EXTEND,
                    XDV_FLAG_SLANT,
                    XDV_FLAG_EMBOLDEN,
                ];
                let is_set = |flag: &&u16| flags & usize::from(**flag) != 0;
                index + 4 * options.iter().filter(is_set).count()
            }
            // Glyphs.
            253 | 254 => {
                if op == 254 && version >= 6 {
                    let length = self.number(2)?;
                    self.bytes(2 * length)?;
                }
                self.bytes(4)?;
                let size = if op == 254 && version < 6 { 6 } else { 10 };
                size * self.number(2)?
            }
            255 => 1,
            _ => 0,
        };
        self.bytes(length)?;
        Some(Step::Other)
    }

    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.rest.split_at_checked(length)?;
        self.rest = rest;
        Some(bytes)
    }

    fn number(&mut self, length: usize) -> Option<usize> {
        let bytes = self.bytes(length)?.iter();
        Some(bytes.fold(0, |number, byte| (number << 8) | usize::from(*byte)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::xdv::XdvBuilder;

    #[test]
    fn all_opcodes_are_passed_over() {
        for version in [5, 7] {
            let mut xdv = XdvBuilder::new();
            xdv.bop(1);
            xdv.push().right4(5).down4(-5).set_rule(1, 2).pop();
            xdv.set_char(65).set_char(300);
            xdv.fnt_def1(1, 1000, "cmr10")
                .select_font(1)
                .select_font(200);
            xdv.special("first");
            if version == 5 {
                xdv.define_native_font_v5(1, 1000, "A", "B", "C");
                xdv.glyph_string_v5(5, &[1, 2], &[3, 4]);
            } else {
                xdv.define_native_font_v7(1, 1000, "Name", 0, Some([1; 4]));
                xdv.define_native_font_v7(2, 1000, "Other", 0, None);
                xdv.text_and_glyphs("ab", 5, &[(1, 0), (2, 0)], &[3, 4]);
            }
            xdv.glyph_array(5, &[(1, 0), (2, 0)], &[3, 4]);
            xdv.pic_file(0, [1, 0, 0, 1, 0, 0], 1, "figure.pdf");
            xdv.special(&"long ".repeat(100));
            xdv.eop();
            let mut bytes = xdv.into_bytes();
            let end = bytes.len();
            bytes.extend(b"\xef\x04next");

            let mut whole = SpecialsAhead::default();
            assert!(whole.read(&bytes, version));
            assert_eq!(
                whole.specials,
                [&b"first"[..], "long ".repeat(100).as_bytes()]
            );
            let mut parts = SpecialsAhead::default();
            for length in 0..end {
                assert!(!parts.read(&bytes[..length], version));
            }
            assert!(parts.read(&bytes[..end], version));
            assert_eq!(parts.specials, whole.specials);
        }
    }

    #[test]
    fn native_font_fake_style_flags_are_skipped() {
        for version in [5u8, 7u8] {
            let mut bytes = Vec::new();
            // bop(1): opcode 139 + 44 bytes
            bytes.push(139);
            bytes.extend(1i32.to_be_bytes());
            bytes.extend([0u8; 40]);

            // define_native_font(252) with color + extend + slant + embolden
            let flags = XDV_FLAG_COLORED | XDV_FLAG_EXTEND | XDV_FLAG_SLANT | XDV_FLAG_EMBOLDEN;
            bytes.push(252);
            bytes.extend(1i32.to_be_bytes()); // font_num
            bytes.extend((10 * 65536i32).to_be_bytes()); // size
            bytes.extend(flags.to_be_bytes());
            if version >= 6 {
                bytes.push(4);
                bytes.extend(b"Font");
                bytes.extend((2u32 << 16).to_be_bytes()); // variable font instance index
            } else {
                for name in [b"PS".as_slice(), b"Fam", b"Sty"] {
                    bytes.push(name.len() as u8);
                    bytes.extend(name);
                }
            }
            bytes.extend([0x11, 0x22, 0x33, 0xFF]); // color RGBA
            bytes.extend((98304i32).to_be_bytes()); // extend 1.5
            bytes.extend((19661i32).to_be_bytes()); // slant 0.3
            bytes.extend((196608i32).to_be_bytes()); // embolden 3.0

            // Following special must be found cleanly with no misalignment.
            bytes.push(239);
            bytes.push(5);
            bytes.extend(b"after");
            bytes.push(140); // eop

            let mut ahead = SpecialsAhead::default();
            assert!(ahead.read(&bytes, version));
            assert_eq!(ahead.specials, [b"after".as_slice()]);
        }
    }
}
