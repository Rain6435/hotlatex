//! Files of the PostScript language: the figure itself, and filters on it.

use std::cell::RefCell;
use std::rc::Rc;

use crate::budget::{Charge, room, work};
use crate::object::{Res, Signal};

const IO_ERROR: Signal = Signal::Error("ioerror");

/// Filters on filters that are followed.
const MAX_FILTERS: usize = 16;

/// Bytes that one filter may give.
const MAX_DECODED: usize = 256 << 20;

#[derive(Clone)]
pub(crate) struct File(Rc<RefCell<Stream>>);

struct Stream {
    data: Vec<u8>,
    pos: usize,
    /// Where the data comes from, until the first byte is read.
    pending: Option<(File, Filter)>,
    /// Encrypted files give their place back to the file around them.
    encrypted: Option<Encrypted>,
    is_jpeg: bool,
    depth: usize,
    charge: Charge,
}

struct Encrypted {
    parent: File,
    start: usize,
    is_hex: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum Filter {
    AsciiHex,
    Ascii85,
    RunLength,
    Lzw {
        early: bool,
        predictor: Predictor,
    },
    Flate(Predictor),
    Jpeg,
    Fax(Fax),
    /// Ends after the mark came that many times, or after so many bytes if the mark is empty.
    SubFile {
        count: usize,
        mark: Vec<u8>,
    },
    Unknown,
}

/// How a fax image is encoded.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Fax {
    pub(crate) kind: i64,
    pub(crate) columns: u32,
    pub(crate) rows: u32,
    pub(crate) end_of_line: bool,
    pub(crate) end_of_block: bool,
    pub(crate) is_aligned: bool,
    pub(crate) black_is_1: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Predictor {
    pub(crate) kind: i64,
    pub(crate) columns: usize,
    pub(crate) colors: usize,
    pub(crate) bits: usize,
}

impl File {
    fn from_stream(stream: Stream) -> Self {
        stream.charge.set(stream.data.len());
        Self(Rc::new(RefCell::new(stream)))
    }

    pub(crate) fn new(data: Vec<u8>) -> Self {
        Self::from_stream(Stream {
            data,
            pos: 0,
            pending: None,
            encrypted: None,
            is_jpeg: false,
            depth: 0,
            charge: Charge::default(),
        })
    }

    pub(crate) fn filtered(source: &Self, filter: Filter) -> Res<Self> {
        let depth = source.0.borrow().depth + 1;
        if depth > MAX_FILTERS {
            return Err(Signal::Error("limitcheck"));
        }
        let is_jpeg = matches!(filter, Filter::Jpeg);
        Ok(Self::from_stream(Stream {
            data: Vec::new(),
            pos: 0,
            pending: Some((source.clone(), filter)),
            encrypted: None,
            is_jpeg,
            depth,
            charge: Charge::default(),
        }))
    }

    /// The part of `parent` that is encrypted from here on.
    pub(crate) fn encrypted(parent: &Self) -> Res<Self> {
        parent.fill()?;
        let depth = parent.0.borrow().depth + 1;
        if depth > MAX_FILTERS {
            return Err(Signal::Error("limitcheck"));
        }
        let (data, start, is_hex) = {
            let mut stream = parent.0.borrow_mut();
            while let Some(b' ' | b'\t' | b'\r' | b'\n') = stream.data.get(stream.pos) {
                stream.pos += 1;
            }
            let start = stream.pos;
            let rest = stream.data.get(start..).unwrap_or_default();
            let is_hex = rest.len() >= 4 && rest[..4].iter().all(u8::is_ascii_hexdigit);
            let bytes = if is_hex {
                hex_digits(rest).0
            } else {
                rest.to_vec()
            };
            (decrypt(&bytes, 55665, 4), start, is_hex)
        };
        Ok(Self::from_stream(Stream {
            data,
            pos: 0,
            pending: None,
            encrypted: Some(Encrypted {
                parent: parent.clone(),
                start,
                is_hex,
            }),
            is_jpeg: false,
            depth,
            charge: Charge::default(),
        }))
    }

    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Reads all that a filter gives, as soon as somebody wants the first byte of it.
    fn fill(&self) -> Res {
        self.fill_raw()?;
        let mut stream = self.0.borrow_mut();
        if std::mem::take(&mut stream.is_jpeg) {
            // The program wants the pixels, not the file.
            stream.data = jpeg_samples(&stream.data)?;
            stream.pos = 0;
            stream.charge.set(stream.data.len());
            work(stream.data.len() / 4);
        }
        Ok(())
    }

    /// The JPEG file that a filter begins with, or `None` if there is none.
    pub(crate) fn read_jpeg(&self) -> Res<Option<Vec<u8>>> {
        if !self.0.borrow().is_jpeg {
            return Ok(None);
        }
        self.fill_raw()?;
        let mut stream = self.0.borrow_mut();
        stream.is_jpeg = false;
        stream.charge.set(0);
        Ok(Some(std::mem::take(&mut stream.data)))
    }

    /// Leaves JPEG files as they are.
    fn fill_raw(&self) -> Res {
        let Some((source, filter)) = self.0.borrow_mut().pending.take() else {
            return Ok(());
        };
        source.fill()?;
        // Whoever reads the end of the memory learns of it at the next step.
        let most = MAX_DECODED.min(room());
        let (data, used) = {
            let stream = source.0.borrow();
            let rest = stream.data.get(stream.pos..).unwrap_or_default();
            decode(&filter, rest, most)?
        };
        work((used + data.len()) / 16);
        source.0.borrow_mut().pos += used;
        let mut stream = self.0.borrow_mut();
        stream.charge.set(data.len());
        stream.data = data;
        Ok(())
    }

    pub(crate) fn peek(&self) -> Res<Option<u8>> {
        self.fill()?;
        let stream = self.0.borrow();
        Ok(stream.data.get(stream.pos).copied())
    }

    pub(crate) fn next(&self) -> Res<Option<u8>> {
        let byte = self.peek()?;
        if byte.is_some() {
            self.0.borrow_mut().pos += 1;
        }
        Ok(byte)
    }

    /// Reads up to `count` bytes.
    pub(crate) fn read(&self, count: usize) -> Res<Vec<u8>> {
        self.fill()?;
        let mut stream = self.0.borrow_mut();
        let start = stream.pos;
        let end = start.saturating_add(count).min(stream.data.len());
        work((end - start.min(end)) / 32);
        stream.pos = end;
        Ok(stream.data.get(start..end).unwrap_or_default().to_vec())
    }

    /// Reads up to `count` bytes that are written as hexadecimal digits.
    pub(crate) fn read_hex(&self, count: usize) -> Res<Vec<u8>> {
        self.fill()?;
        let mut stream = self.0.borrow_mut();
        let mut bytes = Vec::with_capacity(count.min(1 << 16));
        let mut high = None;
        let start = stream.pos;
        while bytes.len() < count {
            let Some(byte) = stream.data.get(stream.pos).copied() else {
                break;
            };
            stream.pos += 1;
            let Some(digit) = hex_digit(byte) else {
                continue;
            };
            match high.take() {
                Some(high) => bytes.push(high << 4 | digit),
                None => high = Some(digit),
            }
        }
        work((stream.pos - start) / 16);
        Ok(bytes)
    }

    pub(crate) fn available(&self) -> Res<usize> {
        self.fill()?;
        let stream = self.0.borrow();
        Ok(stream.data.len().saturating_sub(stream.pos))
    }

    pub(crate) fn position(&self) -> usize {
        self.0.borrow().pos
    }

    pub(crate) fn seek(&self, position: usize) -> Res {
        self.fill()?;
        let mut stream = self.0.borrow_mut();
        if position > stream.data.len() {
            return Err(IO_ERROR);
        }
        stream.pos = position;
        Ok(())
    }

    pub(crate) fn close(&self) {
        let mut stream = self.0.borrow_mut();
        let used = stream.pos;
        stream.pending = None;
        stream.pos = stream.data.len();
        let Some(Encrypted {
            parent,
            start,
            is_hex,
        }) = stream.encrypted.take()
        else {
            return;
        };
        drop(stream);
        // The first four bytes are random.
        let used = used + 4;
        let mut parent = parent.0.borrow_mut();
        let length = if is_hex {
            let rest = parent.data.get(start..).unwrap_or_default();
            let digits = rest.iter().enumerate();
            let mut digits = digits.filter(|(_, byte)| byte.is_ascii_hexdigit());
            digits
                .nth((used * 2).saturating_sub(1))
                .map_or(rest.len(), |(at, _)| at + 1)
        } else {
            used
        };
        parent.pos = (start + length).min(parent.data.len());
    }
}

/// The cipher of Type 1 fonts, without the first `skip` bytes of the result.
pub(crate) fn decrypt(bytes: &[u8], mut key: u16, skip: usize) -> Vec<u8> {
    let decrypted = bytes.iter().map(|&cipher| {
        let plain = cipher ^ (key >> 8) as u8;
        key = (u16::from(cipher).wrapping_add(key))
            .wrapping_mul(52845)
            .wrapping_add(22719);
        plain
    });
    decrypted.skip(skip).collect()
}

pub(crate) const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Reads digits up to `>` or the end, and returns how many bytes that took.
pub(crate) fn hex_digits(source: &[u8]) -> (Vec<u8>, usize) {
    let end = source.iter().position(|byte| *byte == b'>');
    let digits = source[..end.unwrap_or(source.len())].iter();
    let digits: Vec<u8> = digits.filter_map(|byte| hex_digit(*byte)).collect();
    let bytes = digits
        .chunks(2)
        .map(|pair| pair[0] << 4 | pair.get(1).copied().unwrap_or(0));
    (bytes.collect(), end.map_or(source.len(), |end| end + 1))
}

pub(crate) fn ascii85(source: &[u8]) -> (Vec<u8>, usize) {
    let mut bytes = Vec::with_capacity(source.len() / 5 * 4);
    let mut group = [0u8; 5];
    let mut count = 0;
    let mut used = 0;
    let value = |group: &[u8; 5]| {
        let sum = group.iter().fold(0u32, |sum, digit| {
            sum.wrapping_mul(85).wrapping_add(u32::from(*digit))
        });
        sum.to_be_bytes()
    };
    while let Some(&byte) = source.get(used) {
        used += 1;
        match byte {
            b'!'..=b'u' => {
                group[count] = byte - b'!';
                count += 1;
                if count == 5 {
                    bytes.extend(value(&group));
                    count = 0;
                }
            }
            b'z' if count == 0 => bytes.extend([0; 4]),
            b'~' => {
                // The `>` may be on the next line.
                let rest = &source[used..];
                if let Some(end) = rest.iter().take(8).position(|byte| *byte == b'>') {
                    used += end + 1;
                }
                break;
            }
            _ => {}
        }
    }
    if count > 1 {
        group[count..].fill(84);
        bytes.extend(&value(&group)[..count - 1]);
    }
    (bytes, used)
}

fn run_length(source: &[u8], most: usize) -> (Vec<u8>, usize) {
    let mut bytes = Vec::new();
    let mut at = 0;
    while let Some(&length) = source.get(at) {
        at += 1;
        let length = usize::from(length);
        if length == 128 || bytes.len() > most {
            break;
        } else if length < 128 {
            let end = (at + length + 1).min(source.len());
            bytes.extend(&source[at..end]);
            at = end;
        } else if let Some(&byte) = source.get(at) {
            bytes.extend(std::iter::repeat_n(byte, 257 - length));
            at += 1;
        }
    }
    (bytes, at)
}

fn lzw(source: &[u8], early: bool, most: usize) -> (Vec<u8>, usize) {
    const CLEAR: usize = 256;
    const END: usize = 257;
    // Each code is a string that is already in the output: its start and length.
    let mut table: Vec<(usize, usize)> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut previous: Option<(usize, usize)> = None;
    let (mut bits, mut buffer, mut held) = (9, 0u32, 0);
    let mut at = 0;
    while let Some(&byte) = source.get(at) {
        at += 1;
        buffer = buffer << 8 | u32::from(byte);
        held += 8;
        if held < bits {
            continue;
        }
        held -= bits;
        let code = (buffer >> held) as usize & ((1 << bits) - 1);
        if code == END || bytes.len() > most {
            break;
        }
        if code == CLEAR {
            table.clear();
            previous = None;
            bits = 9;
            continue;
        }
        let start = bytes.len();
        if code < CLEAR {
            bytes.push(code as u8);
        } else if let Some(&(from, length)) = table.get(code - 258) {
            bytes.extend_from_within(from..from + length);
        } else if let Some((from, length)) = previous
            && code - 258 == table.len()
        {
            bytes.extend_from_within(from..from + length);
            bytes.push(bytes[from]);
        } else {
            break;
        }
        if let Some((from, length)) = previous
            && table.len() < 4096 - 258
        {
            // The new string goes on with the first byte of this one, which follows it.
            table.push((from, length + 1));
        }
        previous = Some((start, bytes.len() - start));
        let next = table.len() + 258 + usize::from(early);
        bits = match next + 1 {
            0..=512 => 9,
            513..=1024 => 10,
            1025..=2048 => 11,
            _ => 12,
        };
    }
    (bytes, at)
}

fn flate(source: &[u8], most: usize) -> Res<(Vec<u8>, usize)> {
    use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
    let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER
        | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let mut state = Box::<DecompressorOxide>::default();
    let mut bytes = vec![0; (source.len() * 4).max(1 << 12).min(most.max(1 << 12))];
    let (mut read, mut written) = (0, 0);
    loop {
        let (status, used, given) =
            decompress(&mut state, &source[read..], &mut bytes, written, flags);
        read += used;
        written += given;
        let is_full = status == miniz_oxide::inflate::TINFLStatus::HasMoreOutput;
        if !is_full || bytes.len() >= most {
            break;
        }
        bytes.resize((bytes.len() * 2).min(most), 0);
    }
    bytes.truncate(written);
    if written == 0 && !source.is_empty() {
        return Err(IO_ERROR);
    }
    Ok((bytes, read))
}

/// Undoes the differences to the left or upper neighbour.
fn undo_predictor(bytes: Vec<u8>, predictor: Predictor) -> Vec<u8> {
    let Predictor {
        kind,
        columns,
        colors,
        bits,
    } = predictor;
    let pixel = (colors * bits).div_ceil(8).max(1);
    let row = (columns.saturating_mul(colors).saturating_mul(bits)).div_ceil(8);
    if kind < 2 || row == 0 || row > MAX_DECODED {
        return bytes;
    }
    if kind == 2 {
        let mut bytes = bytes;
        if bits == 8 {
            for row in bytes.chunks_mut(row) {
                for at in pixel..row.len() {
                    row[at] = row[at].wrapping_add(row[at - pixel]);
                }
            }
        }
        return bytes;
    }
    let mut result: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut above = vec![0; row];
    for line in bytes.chunks(row + 1) {
        let (kind, line) = (line[0], &line[1..]);
        let mut current = vec![0; row];
        for (at, byte) in line.iter().enumerate() {
            let left = at.checked_sub(pixel).map_or(0, |at| current[at]);
            let corner = at.checked_sub(pixel).map_or(0, |at| above[at]);
            let guess = match kind {
                1 => left,
                2 => above[at],
                3 => u16::midpoint(u16::from(left), u16::from(above[at])) as u8,
                4 => {
                    let [a, b, c] = [left, above[at], corner].map(i32::from);
                    let [to_a, to_b, to_c] = [(b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs()];
                    if to_a <= to_b && to_a <= to_c {
                        left
                    } else if to_b <= to_c {
                        above[at]
                    } else {
                        corner
                    }
                }
                _ => 0,
            };
            current[at] = byte.wrapping_add(guess);
        }
        result.extend(&current[..line.len()]);
        above = current;
    }
    result
}

/// Length of the JPEG file at the start of `source`.
fn jpeg_length(source: &[u8]) -> usize {
    let mut at = 0;
    while at + 1 < source.len() {
        if source[at] != 0xff {
            at += 1;
            continue;
        }
        match source[at + 1] {
            0xd9 => return at + 2,
            0x00 | 0x01 | 0xd0..=0xd8 => at += 2,
            0xff => at += 1,
            _ => {
                let length = source.get(at + 2..at + 4);
                let length = length.map_or(2, |bytes| {
                    usize::from(u16::from_be_bytes([bytes[0], bytes[1]]))
                });
                at += 2 + length;
            }
        }
    }
    source.len()
}

/// Pixels of a JPEG file, with as many bytes each as the file has components.
fn jpeg_samples(file: &[u8]) -> Res<Vec<u8>> {
    use zune_jpeg::JpegDecoder;
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let mut decoder = JpegDecoder::new(ZCursor::new(file));
    decoder.decode_headers().map_err(|_| IO_ERROR)?;
    let space = match decoder.input_colorspace() {
        Some(ColorSpace::Luma) => ColorSpace::Luma,
        Some(ColorSpace::CMYK | ColorSpace::YCCK) => ColorSpace::CMYK,
        _ => ColorSpace::RGB,
    };
    let (width, height) = decoder.dimensions().ok_or(IO_ERROR)?;
    if width.saturating_mul(height).saturating_mul(4) > MAX_DECODED.min(room()) {
        return Err(Signal::Limit);
    }
    decoder.set_options(DecoderOptions::default().jpeg_set_out_colorspace(space));
    decoder.decode().map_err(|_| IO_ERROR)
}

/// Rows of a fax image, as bits.
struct FaxRows {
    bytes: Vec<u8>,
    columns: u32,
    black_is_1: bool,
    most: usize,
}

impl hayro_ccitt::Decoder for FaxRows {
    fn push_row(&mut self, changes: &[u32]) {
        let start = self.bytes.len();
        let length = self.columns.div_ceil(8) as usize;
        if start + length > self.most {
            return;
        }
        self.bytes.resize(start + length, 0);
        let row = &mut self.bytes[start..];
        for pair in changes.chunks(2) {
            let end = pair.get(1).copied().unwrap_or(self.columns);
            for column in pair[0]..end.min(self.columns) {
                row[(column / 8) as usize] |= 0x80 >> (column % 8);
            }
        }
        if !self.black_is_1 {
            row.iter_mut().for_each(|byte| *byte = !*byte);
        }
    }
}

fn fax(source: &[u8], options: Fax, most: usize) -> (Vec<u8>, usize) {
    let mut rows = FaxRows {
        bytes: Vec::new(),
        columns: options.columns,
        black_is_1: options.black_is_1,
        most,
    };
    let settings = hayro_ccitt::DecodeSettings {
        columns: options.columns,
        rows: options.rows,
        end_of_block: options.end_of_block,
        end_of_line: options.end_of_line,
        rows_are_byte_aligned: options.is_aligned,
        encoding: match options.kind {
            ..0 => hayro_ccitt::EncodingMode::Group4,
            0 => hayro_ccitt::EncodingMode::Group3_1D,
            _ => hayro_ccitt::EncodingMode::Group3_2D,
        },
        strict: false,
        cancel: None,
    };
    // Damaged data gives the rows before the damage.
    let used = hayro_ccitt::decode(source, &mut rows, &settings);
    (rows.bytes, used.unwrap_or(source.len()).min(source.len()))
}

fn decode(filter: &Filter, source: &[u8], most: usize) -> Res<(Vec<u8>, usize)> {
    Ok(match filter {
        Filter::AsciiHex => hex_digits(source),
        Filter::Ascii85 => ascii85(source),
        Filter::RunLength => run_length(source, most),
        Filter::Lzw { early, predictor } => {
            let (bytes, used) = lzw(source, *early, most);
            (undo_predictor(bytes, *predictor), used)
        }
        Filter::Flate(predictor) => {
            let (bytes, used) = flate(source, most)?;
            (undo_predictor(bytes, *predictor), used)
        }
        Filter::Jpeg => {
            let length = jpeg_length(source);
            (source[..length].to_vec(), length)
        }
        Filter::Fax(options) => fax(source, *options, most),
        Filter::SubFile { count, mark } => {
            if mark.len() > 1024 {
                return Err(Signal::Error("limitcheck"));
            }
            if mark.is_empty() {
                let end = if *count == 0 { source.len() } else { *count };
                let end = end.min(source.len());
                return Ok((source[..end].to_vec(), end));
            }
            let mut at = 0;
            let mut left = *count;
            while at < source.len() {
                if !source[at..].starts_with(mark) {
                    at += 1;
                } else if left == 0 {
                    return Ok((source[..at].to_vec(), at));
                } else {
                    at += mark.len();
                    left -= 1;
                    if left == 0 {
                        // The last mark still belongs to the data.
                        return Ok((source[..at].to_vec(), at));
                    }
                }
            }
            (source.to_vec(), source.len())
        }
        Filter::Unknown => return Err(IO_ERROR),
    })
}

/// Returns whether `source` already contains the end-of-data marker for `filter`.
pub(crate) fn has_eod(filter: &Filter, source: &[u8]) -> bool {
    match filter {
        Filter::AsciiHex => source.contains(&b'>'),
        Filter::Ascii85 => source.windows(2).any(|w| w == b"~>"),
        Filter::RunLength => {
            let mut at = 0usize;
            while let Some(&length) = source.get(at) {
                at += 1;
                let length = usize::from(length);
                if length == 128 {
                    return true;
                } else if length < 128 {
                    at = at.saturating_add(length + 1);
                } else {
                    at = at.saturating_add(1);
                }
            }
            false
        }
        Filter::SubFile { count, mark } => {
            if mark.is_empty() {
                return *count > 0 && source.len() >= *count;
            }
            let mut at = 0usize;
            let mut left = *count;
            while at < source.len() {
                if !source[at..].starts_with(mark) {
                    at += 1;
                } else if left == 0 {
                    return true;
                } else {
                    at += mark.len();
                    left -= 1;
                    if left == 0 {
                        return true;
                    }
                }
            }
            false
        }
        Filter::Jpeg => {
            let mut at = 0usize;
            while at + 1 < source.len() {
                if source[at] != 0xff {
                    at += 1;
                    continue;
                }
                match source[at + 1] {
                    0xd9 => return true,
                    0x00 | 0x01 | 0xd0..=0xd8 => at += 2,
                    0xff => at += 1,
                    _ => {
                        let Some(bytes) = source.get(at + 2..at + 4) else {
                            return false;
                        };
                        let length = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
                        at += 2 + length;
                    }
                }
            }
            false
        }
        Filter::Flate(_) => {
            use miniz_oxide::inflate::TINFLStatus;
            use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
            let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER;
            let mut state = Box::<DecompressorOxide>::default();
            let mut scratch = vec![0u8; 4096];
            let mut read = 0usize;
            loop {
                let (status, used, _) =
                    decompress(&mut state, &source[read..], &mut scratch, 0, flags);
                read += used;
                match status {
                    TINFLStatus::Done => return true,
                    TINFLStatus::HasMoreOutput if used > 0 || read < source.len() => {}
                    _ => return false,
                }
            }
        }
        Filter::Lzw { early, .. } => {
            const CLEAR: usize = 256;
            const END: usize = 257;
            let mut table_len = 0usize;
            let mut has_prev = false;
            let (mut bits, mut buffer, mut held) = (9usize, 0u32, 0usize);
            for &byte in source {
                buffer = buffer << 8 | u32::from(byte);
                held += 8;
                if held < bits {
                    continue;
                }
                held -= bits;
                let code = (buffer >> held) as usize & ((1 << bits) - 1);
                if code == END {
                    return true;
                }
                if code == CLEAR {
                    table_len = 0;
                    has_prev = false;
                    bits = 9;
                    continue;
                }
                if has_prev && table_len < 4096 - 258 {
                    table_len += 1;
                }
                has_prev = true;
                let next = table_len + 258 + usize::from(*early);
                bits = match next + 1 {
                    0..=512 => 9,
                    513..=1024 => 10,
                    1025..=2048 => 11,
                    _ => 12,
                };
            }
            false
        }
        Filter::Fax(_) | Filter::Unknown => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_leave_what_follows_them() {
        assert_eq!(hex_digits(b"41 4> x"), (b"A@".to_vec(), 5));
        assert_eq!(ascii85(b"87cUR\nDZ~> x"), (b"Hello".to_vec(), 10));
        assert_eq!(run_length(b"\x01ab\xfec\x80x", 99), (b"abccc".to_vec(), 6));
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(b"aaaaaaaaab", 6);
        let length = packed.len();
        let source = [&packed[..], b"rest"].concat();
        assert_eq!(flate(&source, 99), Ok((b"aaaaaaaaab".to_vec(), length)));
        // The example in the PostScript manual.
        let source = [0x80, 0x0b, 0x60, 0x50, 0x22, 0x0c, 0x0c, 0x85, 0x01];
        let expected = [45, 45, 45, 45, 45, 65, 45, 45, 45, 66];
        assert_eq!(lzw(&source, true, 99).0, expected);
    }

    #[test]
    fn png_rows_are_restored() {
        let predictor = Predictor {
            kind: 15,
            columns: 3,
            colors: 1,
            bits: 8,
        };
        let bytes = vec![1, 5, 1, 1, 2, 1, 1, 1, 4, 1, 0, 0];
        assert_eq!(
            undo_predictor(bytes, predictor),
            [5, 6, 7, 6, 7, 8, 7, 7, 8]
        );
    }

    #[test]
    fn encrypted_files_return_their_place() {
        let plain = b"0000ab closefile";
        let mut key = 55665u16;
        let cipher: Vec<u8> = plain
            .iter()
            .map(|byte| {
                let cipher = byte ^ (key >> 8) as u8;
                key = (u16::from(cipher).wrapping_add(key))
                    .wrapping_mul(52845)
                    .wrapping_add(22719);
                cipher
            })
            .collect();
        for is_hex in [false, true] {
            let mut source = if is_hex {
                cipher
                    .chunks(2)
                    .map(|pair| format!("{:02x}{:02x}\n", pair[0], pair[1]))
                    .collect::<String>()
                    .into_bytes()
            } else {
                cipher.clone()
            };
            source.extend(b" 000 rest");
            let file = File::new(source);
            let inner = File::encrypted(&file).unwrap_or_else(|_| panic!("no file"));
            assert_eq!(inner.read(12), Ok(b"ab closefile".to_vec()));
            inner.close();
            let rest = file.read(100).unwrap_or_default();
            assert_eq!(rest.trim_ascii(), b"000 rest", "{is_hex}");
        }
    }
}
