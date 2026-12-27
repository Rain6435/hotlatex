//! Parsers for TeX font metrics (TFM) and virtual fonts (VF).

/// Number of character codes in an 8-bit TeX font.
const CODES: usize = 256;

/// Character widths of a TeX font.
#[derive(Debug, Clone)]
pub(crate) struct Tfm {
    /// Width per character code as a fraction of the font size, scaled by 2^20.
    widths: Vec<Option<i32>>,
}

impl Tfm {
    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let half = |index: usize| -> Option<usize> {
            let bytes = data.get(index * 2..index * 2 + 2)?;
            Some(usize::from(u16::from_be_bytes([bytes[0], bytes[1]])))
        };
        let (header_len, first, last, width_count) = (half(1)?, half(2)?, half(3)?, half(4)?);
        let info_start = 4 * (6 + header_len);
        let count = (last + 1).checked_sub(first)?;
        if last >= CODES {
            return None;
        }
        let width_start = info_start + 4 * count;
        let mut widths = vec![None; CODES];
        for (offset, slot) in widths[first..=last].iter_mut().enumerate() {
            let index = usize::from(*data.get(info_start + 4 * offset)?);
            if index >= width_count {
                return None;
            }
            // Index 0 marks a character that the font does not have.
            if index > 0 {
                *slot = Some(read_i32(data, width_start + 4 * index)?);
            }
        }
        Some(Self { widths })
    }

    /// Returns the advance width of `code` at `size` scaled points, as TeX computes it.
    pub(crate) fn advance(&self, code: u32, size: i32) -> Option<i32> {
        let width = (*self.widths.get(code as usize)?)?;
        Some(scale(width, size))
    }
}

/// Multiplies a size in scaled points by a 2^-20 fraction with TeX's rounding (TeX82 §571).
pub(crate) fn scale(fraction: i32, size: i32) -> i32 {
    let mut z = i64::from(size);
    let mut alpha = 16i64;
    while z >= 0x80_0000 {
        z /= 2;
        alpha += alpha;
    }
    let beta = 256 / alpha;
    let [a, b, c, d] = fraction.to_be_bytes().map(i64::from);
    let magnitude = (((d * z) / 256 + c * z) / 256 + b * z) / beta.max(1);
    let value = match a {
        0 => magnitude,
        255 => magnitude - alpha * z,
        // Outside the range a TFM file may hold.
        _ => (i64::from(fraction) * i64::from(size)) >> 20,
    };
    i32::try_from(value).unwrap_or(0)
}

/// Font that a virtual font draws with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VfFont {
    pub(crate) number: u32,
    /// Size relative to the virtual font, scaled by 2^20.
    pub(crate) scale: i32,
    pub(crate) name: String,
}

/// Virtual font: each character is a short DVI program.
#[derive(Debug, Clone)]
pub(crate) struct VirtualFont {
    pub(crate) fonts: Vec<VfFont>,
    packets: Vec<Option<Vec<u8>>>,
}

impl VirtualFont {
    pub(crate) fn parse(data: &[u8]) -> Option<Self> {
        let mut reader = DviReader::new(data);
        if reader.uint(1)? != 247 || reader.uint(1)? != 202 {
            return None;
        }
        let comment = reader.uint(1)? as usize;
        reader.bytes(comment + 8)?;
        let mut fonts = Vec::new();
        let mut packets = vec![None; CODES];
        loop {
            let op = reader.uint(1)?;
            let (length, code) = match op {
                0..=241 => {
                    let code = reader.uint(1)?;
                    reader.bytes(3)?;
                    (op, code)
                }
                242 => {
                    let length = reader.uint(4)?;
                    let code = reader.uint(4)?;
                    reader.bytes(4)?;
                    (length, code)
                }
                243..=246 => {
                    let number = reader.uint(op as usize - 242)?;
                    reader.bytes(4)?;
                    let scale = reader.int(4)?;
                    reader.bytes(4)?;
                    let area = reader.uint(1)? as usize;
                    let name = reader.uint(1)? as usize;
                    reader.bytes(area)?;
                    let name = String::from_utf8_lossy(reader.bytes(name)?).into_owned();
                    fonts.push(VfFont {
                        number,
                        scale,
                        name,
                    });
                    continue;
                }
                248 => break,
                _ => return None,
            };
            let program = reader.bytes(length as usize)?;
            if let Some(slot) = packets.get_mut(code as usize) {
                *slot = Some(program.to_vec());
            }
        }
        Some(Self { fonts, packets })
    }

    pub(crate) fn packet(&self, code: u32) -> Option<&[u8]> {
        self.packets.get(code as usize)?.as_deref()
    }
}

/// Drawing command of a virtual font character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VfCommand {
    /// Draws a character and, if `advance` is set, moves right by its width.
    Char {
        code: u32,
        advance: bool,
    },
    /// Draws a filled rectangle and, if `advance` is set, moves right by its width.
    Rule {
        height: i32,
        width: i32,
        advance: bool,
    },
    Push,
    Pop,
    /// Moves by fractions of the font size.
    Move {
        right: i32,
        down: i32,
    },
    Font(u32),
    Special(String),
}

/// Decodes a character program. `w`, `x`, `y` and `z` moves become plain moves, and anything after
/// malformed data is dropped.
pub(crate) fn decode_packet(program: &[u8]) -> Vec<VfCommand> {
    let mut out = Vec::new();
    let mut registers = [0i32; 4];
    let mut stack = Vec::new();
    let mut reader = DviReader::new(program);
    while let Some(command) = decode_command(&mut reader, &mut registers) {
        match command {
            VfCommand::Push => stack.push(registers),
            VfCommand::Pop => match stack.pop() {
                Some(saved) => registers = saved,
                None => break,
            },
            _ => {}
        }
        out.push(command);
    }
    out
}

fn decode_command(reader: &mut DviReader<'_>, registers: &mut [i32; 4]) -> Option<VfCommand> {
    let right = |right| VfCommand::Move { right, down: 0 };
    let down = |down| VfCommand::Move { right: 0, down };
    let mut register = |reader: &mut DviReader<'_>, index: usize, length: usize| {
        if length > 0 {
            registers[index] = reader.int(length)?;
        }
        Some(registers[index])
    };
    loop {
        let op = reader.uint(1)?;
        let nth = |first: u32| (op - first) as usize;
        return Some(match op {
            0..=127 => VfCommand::Char {
                code: op,
                advance: true,
            },
            128..=131 | 133..=136 => VfCommand::Char {
                code: reader.uint(if op < 132 { nth(127) } else { nth(132) })?,
                advance: op < 132,
            },
            132 | 137 => VfCommand::Rule {
                height: reader.int(4)?,
                width: reader.int(4)?,
                advance: op == 132,
            },
            138 => continue,
            141 => VfCommand::Push,
            142 => VfCommand::Pop,
            143..=146 => right(reader.int(nth(142))?),
            147..=151 => right(register(reader, 0, nth(147))?),
            152..=156 => right(register(reader, 1, nth(152))?),
            157..=160 => down(reader.int(nth(156))?),
            161..=165 => down(register(reader, 2, nth(161))?),
            166..=170 => down(register(reader, 3, nth(166))?),
            171..=234 => VfCommand::Font(op - 171),
            235..=238 => VfCommand::Font(reader.uint(nth(234))?),
            239..=242 => {
                let length = reader.uint(nth(238))? as usize;
                VfCommand::Special(String::from_utf8_lossy(reader.bytes(length)?).into_owned())
            }
            _ => return None,
        });
    }
}

/// Big-endian reader for the number formats of DVI-like files.
struct DviReader<'a> {
    data: &'a [u8],
}

impl<'a> DviReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn bytes(&mut self, length: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.data.split_at_checked(length)?;
        self.data = tail;
        Some(head)
    }

    fn uint(&mut self, length: usize) -> Option<u32> {
        let bytes = self.bytes(length)?;
        Some(bytes.iter().fold(0, |acc, &b| (acc << 8) | u32::from(b)))
    }

    fn int(&mut self, length: usize) -> Option<i32> {
        let shift = 32 - 8 * u32::try_from(length).ok()?;
        Some((self.uint(length)? << shift).cast_signed() >> shift)
    }
}

fn read_i32(data: &[u8], offset: usize) -> Option<i32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: i32 = 1 << 20;

    #[test]
    fn scale_matches_tex() {
        // cmr10 "H" is 786434/2^20 em; at 10pt TeX typesets it 7.50002pt = 491521sp wide.
        assert_eq!(scale(786_434, 655_360), 491_521);
        assert_eq!(scale(ONE / 2, 655_360), 327_680);
        assert_eq!(scale(-ONE / 2, 655_360), -327_680);
        assert_eq!(scale(ONE, 100 * 65_536), 100 * 65_536);
        assert_eq!(scale(3 * ONE, 200 * 65_536), 600 * 65_536);
    }

    #[test]
    fn decodes_registers_and_nesting() {
        // w1 5, push, w1 7, w0, pop, w0, set_char 65, put1 200
        let program = [148, 5, 141, 148, 7, 147, 142, 147, 65, 133, 200];
        let step = |right| VfCommand::Move { right, down: 0 };
        assert_eq!(
            decode_packet(&program),
            [
                step(5),
                VfCommand::Push,
                step(7),
                step(7),
                VfCommand::Pop,
                step(5),
                VfCommand::Char {
                    code: 65,
                    advance: true
                },
                VfCommand::Char {
                    code: 200,
                    advance: false
                },
            ]
        );
        // Truncated operands end the program.
        assert_eq!(decode_packet(&[65, 146, 0]).len(), 1);
    }

    #[test]
    fn malformed_files_are_rejected() {
        assert!(Tfm::parse(&[]).is_none());
        assert!(Tfm::parse(&[0xff; 64]).is_none());
        assert!(VirtualFont::parse(&[]).is_none());
        assert!(VirtualFont::parse(&[247, 202, 0]).is_none());
    }
}
