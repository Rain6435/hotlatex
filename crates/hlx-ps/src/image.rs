//! Images and masks.

use std::fmt::Write as _;
use std::rc::Rc;

use crate::graphics::{Space, Table, Transfer};
use crate::interpreter::Interpreter;
use crate::matrix::Matrix;
use crate::object::{Dict, Object, RANGE_CHECK, Res, Signal, TYPE_CHECK, UNDEFINED, Value};
use crate::output::{packed_stream, stream};
use crate::stream::File;

const MAX_SIDE: i64 = 60_000;

#[derive(Clone)]
struct Image {
    width: usize,
    height: usize,
    bits: usize,
    matrix: Matrix,
    decode: Option<Vec<f64>>,
    interpolate: bool,
    sources: Vec<Object>,
}

enum Data {
    Samples(Vec<u8>),
    Jpeg(Vec<u8>),
}

impl Interpreter<'_> {
    /// `width height bits matrix source image`, or with a dictionary.
    pub(crate) fn image(&mut self) -> Res {
        if let Some(Value::Dict(_)) = self.stack.last().map(|object| &object.value) {
            let dict = self.pop_dict()?;
            return self.image_from(&dict, false);
        }
        let source = self.pop()?;
        let image = self.pop_image(vec![source], true)?;
        self.draw(&image, &Space::Gray, "")
    }

    pub(crate) fn image_mask(&mut self) -> Res {
        if let Some(Value::Dict(_)) = self.stack.last().map(|object| &object.value) {
            let dict = self.pop_dict()?;
            return self.image_from(&dict, true);
        }
        let source = self.pop()?;
        let mut image = self.pop_image(vec![source], false)?;
        let polarity = self.pop_bool()?;
        let [width, height] = self.pop_sides()?;
        (image.width, image.height) = (width, height);
        image.decode = polarity.then(|| vec![1.0, 0.0]);
        self.draw_mask(&image)
    }

    /// `width height bits matrix source... multi count colorimage`
    pub(crate) fn color_image(&mut self) -> Res {
        let count = self.pop_size()?;
        let is_multiple = self.pop_bool()?;
        let space = match count {
            1 => Space::Gray,
            3 => Space::Rgb,
            4 => Space::Cmyk,
            _ => return Err(RANGE_CHECK),
        };
        let mut sources = Vec::new();
        for _ in 0..if is_multiple { count } else { 1 } {
            sources.push(self.pop()?);
        }
        sources.reverse();
        let image = self.pop_image(sources, true)?;
        self.draw(&image, &space, "")
    }

    fn pop_sides(&mut self) -> Res<[usize; 2]> {
        let height = self.pop_int()?;
        let width = self.pop_int()?;
        let side = |side: i64| match side {
            0..=MAX_SIDE => Ok(side as usize),
            _ => Err(RANGE_CHECK),
        };
        Ok([side(width)?, side(height)?])
    }

    fn pop_image(&mut self, sources: Vec<Object>, with_sides: bool) -> Res<Image> {
        let matrix = self.pop()?.as_numbers().ok_or(TYPE_CHECK)?;
        let matrix = Matrix::from_slice(&matrix).ok_or(RANGE_CHECK)?;
        let (mut bits, mut sides) = (1, [0, 0]);
        if with_sides {
            bits = self.pop_size()?;
            sides = self.pop_sides()?;
        }
        Ok(Image {
            width: sides[0],
            height: sides[1],
            bits,
            matrix,
            decode: None,
            interpolate: false,
            sources,
        })
    }

    fn read_image(&mut self, dict: &Dict) -> Res<Image> {
        let mut side = |name| {
            let side = self.number_entry(dict, name).ok_or(UNDEFINED)?;
            if side >= 0.0 && side <= MAX_SIDE as f64 {
                Ok(side as usize)
            } else {
                Err(RANGE_CHECK)
            }
        };
        let (width, height) = (side("Width")?, side("Height")?);
        let bits = self.number_entry(dict, "BitsPerComponent").unwrap_or(1.0);
        if ![1.0, 2.0, 4.0, 8.0, 12.0, 16.0].contains(&bits) {
            return Err(RANGE_CHECK);
        }
        let bits = bits as usize;
        let matrix = self.entry(dict, "ImageMatrix").and_then(|m| m.as_numbers());
        let matrix = matrix.and_then(|matrix| Matrix::from_slice(&matrix));
        let decode = self.entry(dict, "Decode").and_then(|d| d.as_numbers());
        let interpolate = self.entry(dict, "Interpolate").map(|object| object.value);
        let source = self.entry(dict, "DataSource");
        let is_multiple = self.entry(dict, "MultipleDataSources");
        let is_multiple = is_multiple.is_some_and(|m| matches!(m.value, Value::Bool(true)));
        let sources = match source {
            Some(source) if is_multiple => source.as_array().ok_or(TYPE_CHECK)?.items(),
            source => source.into_iter().collect(),
        };
        Ok(Image {
            width,
            height,
            bits,
            matrix: matrix.ok_or(UNDEFINED)?,
            decode,
            interpolate: matches!(interpolate, Some(Value::Bool(true))),
            sources,
        })
    }

    fn image_from(&mut self, dict: &Dict, is_mask: bool) -> Res {
        let kind = self.number_entry(dict, "ImageType").unwrap_or(1.0);
        if is_mask {
            let image = self.read_image(dict)?;
            return self.draw_mask(&image);
        }
        if kind == 3.0 {
            return self.masked_image(dict);
        }
        let image = self.read_image(dict)?;
        let mut extra = String::new();
        if kind == 4.0 {
            let colors = self.entry(dict, "MaskColor").and_then(|c| c.as_numbers());
            let colors = colors.ok_or(UNDEFINED)?;
            // Either one value or a range for each component.
            let is_range = colors.len() == 2 * self.state.space.components();
            extra.push_str("/Mask[");
            for color in colors {
                let _ = write!(extra, "{color} ");
                if !is_range {
                    let _ = write!(extra, "{color} ");
                }
            }
            extra.push(']');
        }
        let space = self.state.space.clone();
        self.draw(&image, &space, &extra)
    }

    /// An image with a mask of its own, which may be mixed with the samples.
    fn masked_image(&mut self, dict: &Dict) -> Res {
        let mut part = |name| {
            let part = self.entry(dict, name).ok_or(UNDEFINED)?;
            part.as_dict().cloned().ok_or(TYPE_CHECK)
        };
        let (data, mask) = (part("DataDict")?, part("MaskDict")?);
        let mut image = self.read_image(&data)?;
        let mut mask = self.read_image(&mask)?;
        let interleave = self.number_entry(dict, "InterleaveType").unwrap_or(3.0);
        let space = self.state.space.clone();
        let count = space.components();
        if interleave == 3.0 {
            let source = mask.sources.first().cloned();
            if source.is_none() {
                return Err(UNDEFINED);
            }
        } else {
            let bits = image.bits;
            // A mask sample, as wide as the others, or a mask row before each row.
            let mask_row = if interleave == 1.0 {
                0
            } else {
                mask.width.div_ceil(8) * (mask.height / image.height.max(1)).max(1)
            };
            let with_mask = if interleave == 1.0 { count + 1 } else { count };
            let row = (image.width * bits * with_mask).div_ceil(8) + mask_row;
            let length = row.checked_mul(image.height).ok_or(RANGE_CHECK)?;
            let Data::Samples(bytes) = self.read_data(&image.sources.clone(), length)? else {
                return Err(TYPE_CHECK);
            };
            let mut samples = Vec::with_capacity(length);
            let mut masks = Vec::new();
            for row in bytes.chunks(row.max(1)) {
                if interleave == 1.0 {
                    if bits != 8 {
                        self.warn("an image with an unusual mask is missing".to_owned());
                        return Ok(());
                    }
                    let start = masks.len();
                    masks.resize(start + image.width.div_ceil(8), 0u8);
                    for (at, pixel) in row.chunks(count + 1).enumerate() {
                        if pixel[0] != 0 {
                            masks[start + at / 8] |= 0x80 >> (at % 8);
                        }
                        samples.extend(&pixel[1..]);
                    }
                } else {
                    let (first, rest) = row.split_at(mask_row.min(row.len()));
                    masks.extend(first);
                    samples.extend(rest);
                }
            }
            if interleave == 1.0 {
                (mask.width, mask.height, mask.bits) = (image.width, image.height, 1);
            }
            image.sources = vec![Object::text(samples)];
            mask.sources = vec![Object::text(masks)];
        }
        let Some((_, body)) = self.mask_stream(&mask)? else {
            return Ok(());
        };
        let number = self.output.add_object(body)?;
        self.draw(&image, &space, &format!("/Mask {number} 0 R"))
    }

    // ----- Data -----------------------------------------------------------------------------

    /// Reads `length` bytes from a string, a file or a procedure.
    fn read_data(&mut self, sources: &[Object], length: usize) -> Res<Data> {
        self.reserve(length)?;
        if let [source] = sources {
            if let Value::File(file) = &source.value
                && let Some(jpeg) = file.read_jpeg()?
            {
                return Ok(Data::Jpeg(jpeg));
            }
            return Ok(Data::Samples(self.read_source(source, length)?));
        }
        Err(UNDEFINED)
    }

    fn read_source(&mut self, source: &Object, length: usize) -> Res<Vec<u8>> {
        match &source.value {
            Value::File(file) => file.read(length),
            Value::Str(text) => {
                // A string that is too short repeats.
                let bytes = text.bytes();
                if bytes.is_empty() {
                    return Ok(bytes);
                }
                Ok(bytes.iter().copied().cycle().take(length).collect())
            }
            Value::Array(_) if source.exec => {
                let mut bytes = Vec::new();
                while bytes.len() < length {
                    self.call(source)?;
                    let more = self.pop_bytes()?;
                    self.reserve(more.len())?;
                    if more.is_empty() {
                        break;
                    }
                    bytes.extend(more);
                }
                bytes.truncate(length);
                Ok(bytes)
            }
            _ => Err(TYPE_CHECK),
        }
    }

    /// Reads all of a source for a filter.
    pub(crate) fn read_all(&mut self, source: &Object) -> Res<File> {
        match &source.value {
            Value::File(file) => Ok(file.clone()),
            Value::Str(text) => Ok(File::new(text.bytes())),
            Value::Array(_) if source.exec => Ok(File::new(self.read_source(source, 64 << 20)?)),
            _ => Err(TYPE_CHECK),
        }
    }

    /// Reads from a procedure source for a filter, stopping as soon as the procedure returns
    /// an empty string or the filter's end-of-data marker is observed.
    pub(crate) fn read_procedure_for_filter(
        &mut self,
        source: &Object,
        filter: &crate::stream::Filter,
    ) -> Res<(File, bool)> {
        const MAX_BYTES: usize = 64 << 20;
        let mut bytes = Vec::new();
        let mut saw_eod = false;
        while bytes.len() < MAX_BYTES {
            self.call(source)?;
            let more = self.pop_bytes()?;
            self.reserve(more.len())?;
            if more.is_empty() {
                break;
            }
            bytes.extend(more);
            if crate::stream::has_eod(filter, &bytes) {
                saw_eod = true;
                break;
            }
        }
        bytes.truncate(MAX_BYTES);
        Ok((File::new(bytes), saw_eod))
    }

    // ----- Drawing --------------------------------------------------------------------------

    /// Maps the unit square of a PDF image to the page.
    fn placement(&self, image: &Image, height: usize) -> Res<Matrix> {
        let inverse = image.matrix.inverse();
        let inverse = inverse.ok_or(Signal::Error("undefinedresult"))?;
        let (width, height) = (image.width as f64, height as f64);
        let unit = Matrix([width, 0.0, 0.0, -height, 0.0, height]);
        Ok(unit.then(inverse).then(self.state.ctm))
    }

    fn mask_stream(&mut self, image: &Image) -> Res<Option<(Matrix, Vec<u8>)>> {
        let length = image.width.div_ceil(8) * image.height;
        let Data::Samples(data) = self.read_data(&image.sources, length)? else {
            return Err(TYPE_CHECK);
        };
        if length == 0 {
            return Ok(None);
        }
        // Rows that are missing stay unpainted.
        let row = image.width.div_ceil(8);
        let height = data.len() / row;
        if height == 0 {
            return Ok(None);
        }
        let mut data = data;
        data.truncate(height * row);
        let mut dictionary = format!(
            "/Type/XObject/Subtype/Image/Width {}/Height {}/ImageMask true/BitsPerComponent 1",
            image.width, height
        );
        if image.decode.as_deref() == Some(&[1.0, 0.0]) {
            dictionary.push_str("/Decode[1 0]");
        }
        if image.interpolate {
            dictionary.push_str("/Interpolate true");
        }
        Ok(Some((
            self.placement(image, height)?,
            packed_stream(&dictionary, &data),
        )))
    }

    fn draw_mask(&mut self, image: &Image) -> Res {
        if let Some((matrix, stream)) = self.mask_stream(image)?
            && self.can_draw()
        {
            self.output.image(&self.state, stream, matrix)?;
        }
        Ok(())
    }

    fn draw(&mut self, image: &Image, space: &Space, extra: &str) -> Res {
        if !matches!(image.bits, 1 | 2 | 4 | 8 | 12 | 16) {
            return Err(RANGE_CHECK);
        }
        let count = space.components();
        let row = (image.width * image.bits * count).div_ceil(8);
        let length = row.checked_mul(image.height).ok_or(RANGE_CHECK)?;
        if length == 0 {
            return Ok(());
        }
        if image.sources.len() > 1 {
            return self.draw_planes(image, space, extra);
        }
        let data = self.read_data(&image.sources, length)?;
        self.finish_image(image, space, extra, data, length)
    }

    /// Draws an image that has a source for each component.
    fn draw_planes(&mut self, image: &Image, space: &Space, extra: &str) -> Res {
        let count = image.sources.len();
        if count != space.components() || image.bits > 8 {
            self.warn("an image with several sources is missing".to_owned());
            return Err(RANGE_CHECK);
        }
        let plane = (image.width * image.bits).div_ceil(8) * image.height;
        let pixels = image.width * image.height;
        let length = pixels.checked_mul(count).ok_or(RANGE_CHECK)?;
        self.reserve(length)?;
        let mut mixed = vec![0; length];
        let sources = image.sources.clone();
        // Procedures may read row by row from the same file.
        let mut planes: Vec<Vec<u8>> = vec![Vec::new(); count];
        if sources.iter().all(Object::is_procedure) {
            self.reserve(length)?;
            while planes.iter().any(|bytes| bytes.len() < plane) {
                let mut is_done = true;
                for (source, bytes) in sources.iter().zip(&mut planes) {
                    self.call(source)?;
                    let more = self.pop_bytes()?;
                    self.reserve(more.len())?;
                    is_done &= more.is_empty();
                    bytes.extend(more);
                }
                if is_done {
                    break;
                }
            }
        } else {
            for (source, bytes) in sources.iter().zip(&mut planes) {
                self.reserve(plane)?;
                *bytes = self.read_source(source, plane)?;
            }
        }
        let mut received = pixels;
        for (at, bytes) in planes.iter().enumerate() {
            let bytes = expand(bytes, image, 1, |_, value| value);
            received = received.min(bytes.len());
            for (pixel, byte) in mixed.chunks_mut(count).zip(bytes) {
                pixel[at] = byte;
            }
        }
        mixed.truncate(received * count);
        let image = &Image {
            bits: 8,
            ..image.clone()
        };
        self.finish_image(image, space, extra, Data::Samples(mixed), length)
    }

    fn finish_image(
        &mut self,
        image: &Image,
        space: &Space,
        extra: &str,
        data: Data,
        length: usize,
    ) -> Res {
        let (mut width, mut height) = (image.width, image.height);
        let mut data = data;
        if let Data::Samples(samples) = &mut data {
            // Rows that are missing stay unpainted.
            let row = length / height;
            height = samples.len() / row;
            if height == 0 {
                return Ok(());
            }
            samples.truncate(height * row);
        }
        let matrix = self.placement(image, height)?;
        let name = match &data {
            // The number of components in the file is the one that counts.
            Data::Jpeg(bytes) => {
                let found = jpeg_size(bytes).ok_or(Signal::Error("ioerror"))?;
                (width, height) = (found.0, found.1);
                match found.2 {
                    1 if space.components() != 1 => "/DeviceGray".to_owned(),
                    3 if space.components() != 3 => "/DeviceRGB".to_owned(),
                    4 if space.components() != 4 => "/DeviceCMYK".to_owned(),
                    _ => self.image_space(space, 8)?,
                }
            }
            Data::Samples(_) => self.image_space(space, image.bits)?,
        };
        let (data, bits, name) = match data {
            Data::Samples(samples) => {
                let tables = self.state.transfer.as_ref();
                if let Some(tables) = tables.and_then(|transfer| transfer.tables.as_ref()) {
                    let count = space.components();
                    if image.bits <= 8 && matches!(space, Space::Gray | Space::Rgb | Space::Cmyk) {
                        let decode = image.decode.as_deref().unwrap_or_default();
                        let samples = expand(&samples, image, count, |at, value| {
                            let low = decode.get(at * 2).copied().unwrap_or(0.0);
                            let high = decode.get(at * 2 + 1).copied().unwrap_or(1.0);
                            let value = low + value * (high - low);
                            let table = &tables[if count == 1 { 3 } else { at }];
                            let is_ink = count == 4;
                            let light = if is_ink { 1.0 - value } else { value };
                            let light = Transfer::apply(table, light);
                            if is_ink { 1.0 - light } else { light }
                        });
                        let image = Image {
                            bits: 8,
                            decode: None,
                            ..image.clone()
                        };
                        let transfer = self.state.transfer.take();
                        let length = samples.len();
                        let image = Image { height, ..image };
                        let data = Data::Samples(samples);
                        let result = self.finish_image(&image, space, extra, data, length);
                        self.state.transfer = transfer;
                        return result;
                    }
                    self.warn("a transfer function for an image is ignored".to_owned());
                }
                if name.is_empty() {
                    let samples = self.convert_samples(image, space, &samples)?;
                    (Data::Samples(samples), 8, "/DeviceRGB".to_owned())
                } else if image.bits == 12 {
                    (Data::Samples(shorten(&samples, image, space)), 8, name)
                } else {
                    (Data::Samples(samples), image.bits, name)
                }
            }
            jpeg @ Data::Jpeg(_) => (jpeg, 8, name),
        };
        if !self.can_draw() {
            return Ok(());
        }
        let mut dictionary = format!(
            "/Type/XObject/Subtype/Image/Width {width}/Height {height}/ColorSpace {name}\
             /BitsPerComponent {bits}{extra}"
        );
        if let Some(decode) = &image.decode
            && !is_default(decode, space, image.bits)
            && !matches!(space, Space::Tint { count: 2.., .. })
        {
            dictionary.push_str("/Decode[");
            for value in decode {
                let _ = write!(dictionary, "{value} ");
            }
            dictionary.push(']');
        }
        if image.interpolate {
            dictionary.push_str("/Interpolate true");
        }
        let stream = match data {
            Data::Samples(samples) => packed_stream(&dictionary, &samples),
            Data::Jpeg(bytes) => stream(&format!("{dictionary}/Filter/DCTDecode"), &bytes),
        };
        self.output.image(&self.state, stream, matrix)
    }

    /// Writes a colour space for an image. Spaces that PDF describes otherwise become tables of
    /// colours. The result is empty if each pixel has to be converted.
    fn image_space(&mut self, space: &Space, bits: usize) -> Res<String> {
        Ok(match space {
            Space::Gray => "/DeviceGray".to_owned(),
            Space::Rgb => "/DeviceRGB".to_owned(),
            Space::Cmyk => "/DeviceCMYK".to_owned(),
            Space::Lab { ranges } => format!(
                "[/Lab<</WhitePoint[.9505 1 1.089]/Range[{} {} {} {}]>>]",
                ranges[0], ranges[1], ranges[2], ranges[3]
            ),
            Space::Indexed { high, table, .. } => {
                let high = (*high).min(255);
                if let (Space::Indexed { base, .. }, Table::Bytes(bytes)) = (space, table)
                    && let Some(name) = simple_name(base)
                {
                    let length = (high + 1) * base.components();
                    let table = bytes.get(..length).unwrap_or(bytes);
                    return Ok(format!("[/Indexed {name} {high} <{}>]", hex(table)));
                }
                self.color_table(space, high, 1.0)?
            }
            Space::Tint { count: 1, .. } if bits <= 8 => {
                let high = (1usize << bits) - 1;
                self.color_table(space, high, 1.0 / high as f64)?
            }
            Space::Tint { .. } => String::new(),
            Space::Pattern(_) => return Err(TYPE_CHECK),
        })
    }

    fn color_table(&mut self, space: &Space, high: usize, step: f64) -> Res<String> {
        let mut table = Vec::new();
        for index in 0..=high {
            let color = self.color_in(space, &[index as f64 * step], 0)?;
            table.extend(color.rgb().map(|part| (part * 255.0).round() as u8));
        }
        Ok(format!("[/Indexed/DeviceRGB {high} <{}>]", hex(&table)))
    }

    fn convert_samples(&mut self, image: &Image, space: &Space, samples: &[u8]) -> Res<Vec<u8>> {
        let count = space.components();
        if image.bits != 8 {
            self.warn("an image in an unusual colour space is missing".to_owned());
            return Err(RANGE_CHECK);
        }
        let mut converted = Vec::with_capacity(samples.len() / count * 3);
        let mut last: Option<(&[u8], [u8; 3])> = None;
        let mut known: std::collections::HashMap<&[u8], [u8; 3]> = std::collections::HashMap::new();
        for pixel in samples.chunks_exact(count) {
            let color = match last {
                Some((same, color)) if same == pixel => color,
                _ => match known.get(pixel) {
                    Some(color) => *color,
                    None => {
                        let parts: Vec<f64> = pixel.iter().map(|b| f64::from(*b) / 255.0).collect();
                        let color = self.color_in(space, &parts, 0)?.rgb();
                        let color = color.map(|part| (part * 255.0).round() as u8);
                        if known.len() < 1 << 20 {
                            known.insert(pixel, color);
                        }
                        color
                    }
                },
            };
            last = Some((pixel, color));
            converted.extend(color);
        }
        Ok(converted)
    }
}

fn simple_name(space: &Rc<Space>) -> Option<&'static str> {
    match **space {
        Space::Gray => Some("/DeviceGray"),
        Space::Rgb => Some("/DeviceRGB"),
        Space::Cmyk => Some("/DeviceCMYK"),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn is_default(decode: &[f64], space: &Space, bits: usize) -> bool {
    match space {
        Space::Indexed { .. } => decode == [0.0, ((1u32 << bits.min(16)) - 1).into()],
        // The table of colours stands for the values from 0 to 1.
        Space::Lab { .. } => true,
        Space::Tint { .. } => decode.chunks(2).all(|pair| pair == [0.0, 1.0]),
        _ => decode.chunks(2).all(|pair| pair == [0.0, 1.0]),
    }
}

/// Gives each sample of up to 8 bits a byte. `map` gets the component and its value from 0 to 1.
fn expand(samples: &[u8], image: &Image, count: usize, map: impl Fn(usize, f64) -> f64) -> Vec<u8> {
    let (per_row, bits) = (image.width * count, image.bits);
    let row = (per_row * bits).div_ceil(8).max(1);
    let most = (1usize << bits) - 1;
    // Each component has few values.
    let tables: Vec<Vec<u8>> = (0..count)
        .map(|component| {
            let value = |value| map(component, value as f64 / most as f64);
            let bytes = (0..=most).map(|at| (value(at) * 255.0).round() as u8);
            bytes.collect()
        })
        .collect();
    let mut bytes = Vec::with_capacity(samples.len() / row * per_row);
    for row in samples.chunks_exact(row) {
        for at in 0..per_row {
            let bit = at * bits;
            let value = usize::from(row[bit / 8]) >> (8 - bits - bit % 8) & most;
            bytes.push(tables[at % count][value]);
        }
    }
    bytes
}

/// Reduces samples of 12 bits, which PDF does not have, to 8.
fn shorten(samples: &[u8], image: &Image, space: &Space) -> Vec<u8> {
    let per_row = image.width * space.components();
    let row = (per_row * 12).div_ceil(8).max(1);
    let mut short = Vec::with_capacity(per_row * image.height);
    for row in samples.chunks(row) {
        for at in 0..per_row {
            let start = at * 3 / 2;
            let first = row.get(start).copied().unwrap_or(0);
            let second = row.get(start + 1).copied().unwrap_or(0);
            short.push(if at % 2 == 0 {
                first
            } else {
                first << 4 | second >> 4
            });
        }
    }
    short
}

/// Width, height and number of components of a JPEG file.
fn jpeg_size(bytes: &[u8]) -> Option<(usize, usize, u8)> {
    let mut at = 2;
    loop {
        while *bytes.get(at)? != 0xff {
            at += 1;
        }
        let kind = *bytes.get(at + 1)?;
        if kind == 0xff {
            at += 1;
            continue;
        }
        let short = |at: usize| {
            let bytes = bytes.get(at..at + 2)?;
            Some(usize::from(u16::from_be_bytes([bytes[0], bytes[1]])))
        };
        if matches!(kind, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            return Some((short(at + 7)?, short(at + 5)?, *bytes.get(at + 9)?));
        }
        at += 2 + if matches!(kind, 0x01 | 0xd0..=0xd8) {
            0
        } else {
            short(at + 2)?
        };
    }
}
