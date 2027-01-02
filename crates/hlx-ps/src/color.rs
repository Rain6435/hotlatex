//! Colour spaces, patterns and shadings.

use std::fmt::Write as _;
use std::rc::Rc;

use crate::graphics::{Color, Paint, Space, Table};
use crate::interpreter::Interpreter;
use crate::matrix::Matrix;
use crate::object::{Dict, Key, Object, RANGE_CHECK, Res, Signal, TYPE_CHECK, UNDEFINED, Value};
use crate::output::{packed_stream, stream, write_matrix, write_number};

/// Spaces inside of spaces that are followed.
const MAX_DEPTH: usize = 8;

impl Color {
    pub(crate) fn rgb(self) -> [f64; 3] {
        match self {
            Self::Gray(level) => [level; 3],
            Self::Rgb(parts) => parts,
            Self::Cmyk([c, m, y, k]) => [c, m, y].map(|part| (1.0 - part - k).max(0.0)),
        }
    }

    pub(crate) fn gray(self) -> f64 {
        match self {
            Self::Gray(level) => level,
            _ => {
                let [r, g, b] = self.rgb();
                0.3 * r + 0.59 * g + 0.11 * b
            }
        }
    }

    pub(crate) fn cmyk(self) -> [f64; 4] {
        match self {
            Self::Gray(level) => [0.0, 0.0, 0.0, 1.0 - level],
            Self::Cmyk(parts) => parts,
            Self::Rgb(parts) => {
                let [c, m, y] = parts.map(|part| 1.0 - part);
                let k = c.min(m).min(y);
                [c - k, m - k, y - k, k]
            }
        }
    }
}

pub(crate) fn hsb_to_rgb([hue, saturation, brightness]: [f64; 3]) -> [f64; 3] {
    let sector = hue.rem_euclid(1.0) * 6.0;
    let part = sector.fract();
    let low = brightness * (1.0 - saturation);
    let falling = brightness * (1.0 - saturation * part);
    let rising = brightness * (1.0 - saturation * (1.0 - part));
    match sector as u8 {
        0 => [brightness, rising, low],
        1 => [falling, brightness, low],
        2 => [low, brightness, rising],
        3 => [low, falling, brightness],
        4 => [rising, low, brightness],
        _ => [brightness, low, falling],
    }
}

pub(crate) fn rgb_to_hsb([r, g, b]: [f64; 3]) -> [f64; 3] {
    let high = r.max(g).max(b);
    let range = high - r.min(g).min(b);
    if range <= 0.0 {
        return [0.0, 0.0, high];
    }
    let hue = if high == r {
        (g - b) / range
    } else if high == g {
        2.0 + (b - r) / range
    } else {
        4.0 + (r - g) / range
    };
    [(hue / 6.0).rem_euclid(1.0), range / high, high]
}

impl Interpreter<'_> {
    pub(crate) fn read_space(&mut self, object: &Object, depth: usize) -> Res<Space> {
        if depth > MAX_DEPTH {
            return Err(Signal::Error("limitcheck"));
        }
        let (name, parts) = match &object.value {
            Value::Name(name) => (*name, Vec::new()),
            Value::Array(array) => {
                let items = array.items();
                let name = items.first().and_then(Object::as_name).ok_or(TYPE_CHECK)?;
                (name, items)
            }
            _ => return Err(TYPE_CHECK),
        };
        let part = |at: usize| parts.get(at).cloned().ok_or(RANGE_CHECK);
        let name = self.names.text(name);
        Ok(match name.as_str() {
            "DeviceGray" | "CIEBasedA" | "CalGray" | "G" => Space::Gray,
            "DeviceRGB" | "CIEBasedDEF" | "CalRGB" | "RGB" => Space::Rgb,
            "DeviceCMYK" | "CIEBasedDEFG" | "CMYK" => Space::Cmyk,
            "CIEBasedABC" => {
                let dict = part(1)?.as_dict().cloned().ok_or(TYPE_CHECK)?;
                let ranges = self.entry(&dict, "RangeABC").and_then(|r| r.as_numbers());
                // Three equal ranges from 0 to 1 are a kind of RGB, others a kind of Lab.
                match ranges.as_deref() {
                    Some([_, l, a0, a1, b0, b1]) if *l > 1.0 => Space::Lab {
                        ranges: [*a0, *a1, *b0, *b1],
                    },
                    _ => Space::Rgb,
                }
            }
            "ICCBased" => {
                let dict = part(1)?;
                let dict = dict.as_dict().ok_or(TYPE_CHECK)?;
                match self.number_entry(dict, "N") {
                    Some(1.0) => Space::Gray,
                    Some(4.0) => Space::Cmyk,
                    _ => Space::Rgb,
                }
            }
            "Indexed" => {
                let base = Rc::new(self.read_space(&part(1)?, depth + 1)?);
                let high = part(2)?.as_int().ok_or(TYPE_CHECK)?;
                let high = usize::try_from(high).ok().filter(|high| *high < 4096);
                let high = high.ok_or(RANGE_CHECK)?;
                let table = part(3)?;
                let table = match table.as_bytes() {
                    Some(mut bytes) => {
                        bytes.truncate((high + 1) * base.components());
                        Table::Bytes(Rc::from(bytes))
                    }
                    None if table.is_procedure() => Table::Procedure(table),
                    None => return Err(TYPE_CHECK),
                };
                Space::Indexed { base, high, table }
            }
            "Separation" | "DeviceN" => {
                let names = part(1)?;
                let count = names.as_array().map_or(1, |names| names.len);
                if count > 64 {
                    return Err(Signal::Error("limitcheck"));
                }
                Space::Tint {
                    count,
                    other: Rc::new(self.read_space(&part(2)?, depth + 1)?),
                    convert: part(3)?,
                }
            }
            "Pattern" => Space::Pattern(match parts.get(1) {
                Some(base) => Some(Rc::new(self.read_space(base, depth + 1)?)),
                None => None,
            }),
            _ => return Err(UNDEFINED),
        })
    }

    pub(crate) fn set_space(&mut self, object: Object) -> Res {
        // Names may stand for spaces that the program has defined.
        let space = self.read_space(&object, 0)?;
        let first = match &space {
            Space::Tint { count, .. } => vec![1.0; *count],
            Space::Cmyk => vec![0.0, 0.0, 0.0, 1.0],
            _ => vec![0.0; space.components()],
        };
        let is_pattern = matches!(space, Space::Pattern(_));
        self.state.space = space;
        self.state.space_object = if object.as_array().is_some() {
            object
        } else {
            Object::array(vec![object])
        };
        self.state.pattern = None;
        self.state.components.clone_from(&first);
        if !is_pattern {
            self.set_color(&first)?;
        }
        Ok(())
    }

    /// Selects one of the three spaces that need no setup, and a colour in it.
    pub(crate) fn set_device_color(&mut self, name: &str, space: Space, parts: &[f64]) -> Res {
        self.state.space = space;
        self.state.pattern = None;
        let name = self.name(name);
        let is_known = self
            .state
            .space_object
            .as_array()
            .filter(|array| array.len == 1)
            .and_then(|array| array.get(0))
            .is_some_and(|object| object.as_name() == Some(name));
        if !is_known {
            self.state.space_object = Object::array(vec![Object::new(Value::Name(name))]);
        }
        self.set_color(parts)
    }

    pub(crate) fn set_color(&mut self, parts: &[f64]) -> Res {
        let space = self.state.space.clone();
        let color = self.color_in(&space, parts, 0)?;
        self.state.components = parts.to_vec();
        self.state.paint = Paint::Color(color);
        Ok(())
    }

    /// Converts a colour to one that PDF knows without further definitions.
    pub(crate) fn color_in(&mut self, space: &Space, parts: &[f64], depth: usize) -> Res<Color> {
        if depth > MAX_DEPTH {
            return Err(Signal::Error("limitcheck"));
        }
        let part = |at: usize| parts.get(at).copied().unwrap_or(0.0);
        let unit = |at: usize| part(at).clamp(0.0, 1.0);
        match space {
            Space::Gray => Ok(Color::Gray(unit(0))),
            Space::Rgb => Ok(Color::Rgb([unit(0), unit(1), unit(2)])),
            Space::Cmyk => Ok(Color::Cmyk([unit(0), unit(1), unit(2), unit(3)])),
            Space::Lab { .. } => Ok(Color::Rgb(lab_to_rgb([part(0), part(1), part(2)]))),
            Space::Indexed { base, high, table } => {
                let index = part(0).clamp(0.0, *high as f64) as usize;
                let count = base.components();
                let parts: Vec<f64> = match table {
                    Table::Bytes(bytes) => {
                        let entry = bytes.get(index * count..(index + 1) * count);
                        let entry = entry.unwrap_or_default().iter();
                        entry.map(|byte| f64::from(*byte) / 255.0).collect()
                    }
                    Table::Procedure(procedure) => {
                        self.push_int(index as i64)?;
                        self.call(procedure)?;
                        self.pop_parts(count)?
                    }
                };
                let parts = match **base {
                    Space::Lab {
                        ranges: [a0, a1, b0, b1],
                    } if matches!(table, Table::Bytes(_)) => {
                        let at = |index: usize| parts.get(index).copied().unwrap_or(0.0);
                        vec![
                            at(0) * 100.0,
                            a0 + at(1) * (a1 - a0),
                            b0 + at(2) * (b1 - b0),
                        ]
                    }
                    _ => parts,
                };
                self.color_in(base, &parts, depth + 1)
            }
            Space::Tint {
                count,
                other,
                convert,
            } => {
                for at in 0..*count {
                    self.push_number(part(at))?;
                }
                self.call(convert)?;
                let parts = self.pop_parts(other.components())?;
                self.color_in(other, &parts, depth + 1)
            }
            Space::Pattern(_) => Err(TYPE_CHECK),
        }
    }

    pub(crate) fn pop_parts(&mut self, count: usize) -> Res<Vec<f64>> {
        let mut parts = vec![0.0; count];
        for part in parts.iter_mut().rev() {
            *part = self.pop_number()?;
        }
        Ok(parts)
    }

    /// `settransfer`, or `setcolortransfer` for red, green, blue and gray.
    pub(crate) fn set_transfer(&mut self, procedures: [Object; 4]) -> Res {
        let mut tables: [Vec<f64>; 4] = Default::default();
        for (procedure, table) in procedures.iter().zip(&mut tables) {
            for at in 0..=255 {
                let value = f64::from(at) / 255.0;
                self.push_number(value)?;
                self.call(procedure)?;
                table.push(self.pop_number()?.clamp(0.0, 1.0));
            }
        }
        let is_same = tables.iter().all(|table| {
            let mut table = table.iter().enumerate();
            table.all(|(at, value)| (value - at as f64 / 255.0).abs() < 1e-3)
        });
        let is_empty = procedures
            .iter()
            .all(|procedure| procedure.as_array().is_some_and(|array| array.len == 0));
        self.state.transfer = (!is_empty).then(|| {
            Rc::new(crate::graphics::Transfer {
                procedures,
                tables: (!is_same).then_some(tables),
            })
        });
        Ok(())
    }

    // ----- Patterns -------------------------------------------------------------------------

    pub(crate) fn make_pattern(&mut self) -> Res {
        let matrix = self.pop()?.as_numbers().ok_or(TYPE_CHECK)?;
        let matrix = Matrix::from_slice(&matrix).ok_or(RANGE_CHECK)?;
        let pattern = self.pop_dict()?.copy();
        let whole = matrix.then(self.state.ctm);
        let key = self.name("hlx@matrix");
        pattern.put(Key::Name(key), Object::numbers(&whole.0));
        self.push(Object::new(Value::Dict(pattern)))
    }

    pub(crate) fn set_pattern(&mut self, pattern: Dict, parts: &[f64]) -> Res {
        if let Space::Pattern(Some(base)) = &self.state.space {
            let base = Rc::clone(base);
            let color = self.color_in(&base, parts, 0)?;
            self.state.paint = Paint::Color(color);
        }
        let color = self.state.paint.clone();
        self.state.components = parts.to_vec();
        self.state.pattern = Some(pattern.clone());
        // The same pattern in the same colour is there already.
        let used = self.name("hlx@used");
        let is_colored = self.number_entry(&pattern, "PaintType") != Some(2.0);
        if is_colored && let Some(index) = pattern.name(used).and_then(|index| index.as_int()) {
            self.state.paint = Paint::Pattern(index as usize);
            return Ok(());
        }
        let matrix = self.entry(&pattern, "hlx@matrix");
        let matrix = matrix.and_then(|matrix| matrix.as_numbers());
        let matrix = matrix.and_then(|matrix| Matrix::from_slice(&matrix));
        let matrix = matrix.unwrap_or(Matrix::IDENTITY);
        let mut text = String::new();
        write_matrix(&mut text, matrix);
        let object = if self.number_entry(&pattern, "PatternType") == Some(2.0) {
            let shading = self.entry(&pattern, "Shading");
            let shading = shading.as_ref().and_then(Object::as_dict).cloned();
            let shading = self.write_shading(&shading.ok_or(TYPE_CHECK)?)?;
            let Some(shading) = shading else {
                // Nothing says what is there instead.
                return Ok(());
            };
            format!("<</PatternType 2/Matrix[{text}]/Shading {shading} 0 R>>").into_bytes()
        } else {
            self.tiling(&pattern, &color, &text)?
        };
        let object = self.output.add_object(object)?;
        let index = self.output.add_pattern(object);
        if is_colored {
            pattern.put(Key::Name(used), Object::int(index as i64));
        }
        self.state.paint = Paint::Pattern(index);
        Ok(())
    }

    fn tiling(&mut self, pattern: &Dict, color: &Paint, matrix: &str) -> Res<Vec<u8>> {
        let area = self
            .entry(pattern, "BBox")
            .and_then(|area| area.as_numbers());
        let area = area.filter(|area| area.len() == 4).ok_or(RANGE_CHECK)?;
        let step = |step: Option<f64>, size: f64| {
            let step = step.filter(|step| *step != 0.0 && step.is_finite());
            step.unwrap_or(size)
        };
        let x_step = self.number_entry(pattern, "XStep");
        let y_step = self.number_entry(pattern, "YStep");
        let steps = [
            step(x_step, area[2] - area[0]),
            step(y_step, area[3] - area[1]),
        ];
        let paint = self.entry(pattern, "PaintProc").ok_or(UNDEFINED)?;

        // The cell has its own coordinates, in which nothing of the page applies.
        let mut state = crate::graphics::GState::new(self.state.space_object.clone());
        if !matches!(color, Paint::Pattern(_)) {
            state.paint = color.clone();
        }
        let outer = std::mem::replace(&mut self.state, state);
        let saved = std::mem::take(&mut self.saved);
        let aside = self.output.begin_aside();
        let result = self
            .push(Object::new(Value::Dict(pattern.clone())))
            .and_then(|()| self.call(&paint));
        let content = self.output.end_aside(aside);
        self.state = outer;
        self.saved = saved;
        result?;

        let mut bounds = String::new();
        area.iter()
            .for_each(|value| write_number(&mut bounds, *value));
        let mut dictionary = format!(
            "/PatternType 1/PaintType 1/TilingType 1/BBox[{bounds}]/Matrix[{matrix}]/Resources 5 0 R"
        );
        for (name, step) in [("XStep", steps[0]), ("YStep", steps[1])] {
            let _ = write!(dictionary, "/{name} ");
            write_number(&mut dictionary, step);
        }
        Ok(packed_stream(&dictionary, content.as_bytes()))
    }

    // ----- Shadings -------------------------------------------------------------------------

    /// Writes a shading dictionary, and returns the number of the object, or `None` for one that
    /// cannot be shown.
    pub(crate) fn write_shading(&mut self, shading: &Dict) -> Res<Option<usize>> {
        let kind = self.number_entry(shading, "ShadingType").ok_or(UNDEFINED)?;
        let space_object = self.entry(shading, "ColorSpace").ok_or(UNDEFINED)?;
        let Some(space) = self.write_space(&space_object, 0)? else {
            return Ok(None);
        };
        let has_function = self.entry(shading, "Function").is_some();
        let data_source = if kind >= 4.0 {
            self.entry(shading, "DataSource")
        } else {
            None
        };
        let is_array_source = data_source
            .as_ref()
            .is_some_and(|data| matches!(data.value, Value::Array(_)));
        let mut dictionary = format!("/ShadingType {kind}/ColorSpace {space}");
        for name in ["Background", "BBox", "Domain", "Matrix", "Coords", "Decode"] {
            if is_array_source && name == "Decode" {
                continue;
            }
            if let Some(numbers) = self
                .entry(shading, name)
                .and_then(|value| value.as_numbers())
            {
                let _ = write!(dictionary, "/{name}[");
                numbers
                    .iter()
                    .for_each(|value| write_number_precise(&mut dictionary, *value));
                dictionary.push(']');
            }
        }
        for name in [
            "BitsPerCoordinate",
            "BitsPerComponent",
            "BitsPerFlag",
            "VerticesPerRow",
        ] {
            if is_array_source
                && matches!(
                    name,
                    "BitsPerCoordinate" | "BitsPerComponent" | "BitsPerFlag"
                )
            {
                continue;
            }
            if let Some(value) = self.number_entry(shading, name) {
                let _ = write!(dictionary, "/{name} {value}");
            }
        }
        let extend = self.entry(shading, "Extend");
        if let Some(extend) = extend.as_ref().and_then(Object::as_array) {
            let is_true = |object: &Object| matches!(object.value, Value::Bool(true));
            let extend: Vec<bool> = extend.items().iter().map(is_true).collect();
            if let [start, end] = *extend.as_slice() {
                let _ = write!(dictionary, "/Extend[{start} {end}]");
            }
        }
        if let Some(function) = self.entry(shading, "Function") {
            let function = self.write_functions(&function, 0)?;
            let _ = write!(dictionary, "/Function {function}");
        }
        if kind < 4.0 {
            let shading = format!("<<{dictionary}>>").into_bytes();
            return self.output.add_object(shading).map(Some);
        }
        let data = match data_source.map(|data| data.value) {
            Some(Value::Str(text)) => text.bytes(),
            Some(Value::File(file)) => file.read(usize::MAX)?,
            Some(Value::Array(array)) => {
                let Some(numbers) = Object::new(Value::Array(array)).as_numbers() else {
                    self.warn("a shading with its points in an array is missing".to_owned());
                    return Ok(None);
                };
                let parsed_space = self.read_space(&space_object, 0)?;
                let components = if has_function {
                    1
                } else {
                    space_components(&parsed_space)
                };
                let Some((encoded, decode, has_flag)) =
                    encode_shading_array(kind, components, &numbers)
                else {
                    self.warn("a shading with its points in an array is missing".to_owned());
                    return Ok(None);
                };
                dictionary.push_str("/BitsPerCoordinate 32/BitsPerComponent 16");
                if has_flag {
                    dictionary.push_str("/BitsPerFlag 8");
                }
                dictionary.push_str("/Decode[");
                decode
                    .iter()
                    .for_each(|value| write_number_precise(&mut dictionary, *value));
                dictionary.push(']');
                encoded
            }
            _ => {
                self.warn("a shading with its points in an array is missing".to_owned());
                return Ok(None);
            }
        };
        self.reserve(data.len())?;
        self.output.add_stream(&dictionary, &data).map(Some)
    }

    fn write_functions(&mut self, function: &Object, depth: usize) -> Res<String> {
        if depth > MAX_DEPTH {
            return Err(Signal::Error("limitcheck"));
        }
        // The same functions may be in many places.
        self.spend(1000)?;
        if let Some(functions) = function.as_array() {
            let mut list = String::from("[");
            for function in functions.items() {
                list.push_str(&self.write_functions(&function, depth + 1)?);
                list.push(' ');
            }
            list.push(']');
            return Ok(list);
        }
        let function = function.as_dict().ok_or(TYPE_CHECK)?;
        let kind = self
            .number_entry(function, "FunctionType")
            .ok_or(UNDEFINED)?;
        let mut dictionary = format!("/FunctionType {kind}");
        for name in [
            "Domain", "Range", "Size", "Encode", "Decode", "C0", "C1", "Bounds",
        ] {
            if let Some(numbers) = self
                .entry(function, name)
                .and_then(|value| value.as_numbers())
            {
                let _ = write!(dictionary, "/{name}[");
                numbers
                    .iter()
                    .for_each(|value| write_number_precise(&mut dictionary, *value));
                dictionary.push(']');
            }
        }
        for name in ["N", "BitsPerSample", "Order"] {
            if let Some(value) = self.number_entry(function, name) {
                let _ = write!(dictionary, "/{name} {value}");
            }
        }
        if let Some(functions) = self.entry(function, "Functions") {
            let functions = self.write_functions(&functions, depth + 1)?;
            let _ = write!(dictionary, "/Functions {functions}");
        }
        let object = if kind == 0.0 {
            let data = match self.entry(function, "DataSource").map(|data| data.value) {
                Some(Value::Str(text)) => text.bytes(),
                Some(Value::File(file)) => file.read(usize::MAX)?,
                _ => return Err(TYPE_CHECK),
            };
            self.reserve(data.len())?;
            stream(&dictionary, &data)
        } else {
            format!("<<{dictionary}>>").into_bytes()
        };
        Ok(format!("{} 0 R", self.output.add_object(object)?))
    }

    /// Writes a colour space for shadings. Spot colours need the tint as a function, which gets
    /// sampled.
    fn write_space(&mut self, object: &Object, depth: usize) -> Res<Option<String>> {
        const SAMPLES: usize = 64;
        let space = self.read_space(object, depth)?;
        Ok(Some(match &space {
            Space::Gray => "/DeviceGray".to_owned(),
            Space::Rgb => "/DeviceRGB".to_owned(),
            Space::Cmyk => "/DeviceCMYK".to_owned(),
            Space::Lab { ranges } => format!(
                "[/Lab<</WhitePoint[.9505 1 1.089]/Range[{} {} {} {}]>>]",
                ranges[0], ranges[1], ranges[2], ranges[3]
            ),
            Space::Tint { count: 1, .. } => {
                let mut samples = Vec::with_capacity(SAMPLES * 3);
                for at in 0..SAMPLES {
                    let tint = at as f64 / (SAMPLES - 1) as f64;
                    let color = self.color_in(&space, &[tint], 0)?.rgb();
                    samples.extend(color.map(|part| (part * 255.0).round() as u8));
                }
                let function = stream(
                    &format!(
                        "/FunctionType 0/Domain[0 1]/Range[0 1 0 1 0 1]/Size[{SAMPLES}]/BitsPerSample 8"
                    ),
                    &samples,
                );
                let function = self.output.add_object(function)?;
                format!("[/Separation/Tint/DeviceRGB {function} 0 R]")
            }
            Space::Indexed { .. } | Space::Tint { .. } | Space::Pattern(_) => {
                self.warn("a shading in an unusual colour space is missing".to_owned());
                return Ok(None);
            }
        }))
    }
}

fn write_number_precise(content: &mut String, value: f64) {
    let _ = write!(content, "{} ", (value * 1e6).round() / 1e6);
}

fn space_components(space: &Space) -> usize {
    match space {
        Space::Gray => 1,
        Space::Rgb | Space::Lab { .. } => 3,
        Space::Cmyk => 4,
        Space::Tint { count, .. } => *count,
        Space::Indexed { .. } | Space::Pattern(_) => 1,
    }
}

/// Encodes a PostScript shading `DataSource` array for types 4, 5, 6, and 7 into a
/// byte-aligned PDF shading stream (`BitsPerFlag 8`, `BitsPerCoordinate 32`,
/// `BitsPerComponent 16`) and returns `(stream_bytes, decode_array, has_flag)`.
fn encode_shading_array(
    kind: f64,
    components: usize,
    numbers: &[f64],
) -> Option<(Vec<u8>, Vec<f64>, bool)> {
    let kind_int = kind as i64;
    if (kind - kind_int as f64).abs() > 1e-6 || components == 0 {
        return None;
    }
    let has_flag = matches!(kind_int, 4 | 6 | 7);
    if !matches!(kind_int, 4..=7) {
        return None;
    }
    if numbers.iter().any(|v| !v.is_finite()) {
        return None;
    }

    enum Record {
        Vertex {
            flag: Option<u8>,
            x: f64,
            y: f64,
            colors: Vec<f64>,
        },
        Patch {
            flag: u8,
            coords: Vec<(f64, f64)>,
            colors: Vec<f64>,
        },
    }

    let mut records = Vec::new();
    let mut at = 0usize;
    while at < numbers.len() {
        match kind_int {
            4 | 5 => {
                let flag = if kind_int == 4 {
                    let f = *numbers.get(at)?;
                    at += 1;
                    Some(f.round().clamp(0.0, 2.0) as u8)
                } else {
                    None
                };
                let x = *numbers.get(at)?;
                let y = *numbers.get(at + 1)?;
                let colors = numbers.get(at + 2..at + 2 + components)?.to_vec();
                at += 2 + components;
                records.push(Record::Vertex { flag, x, y, colors });
            }
            6 | 7 => {
                let flag = numbers.get(at)?.round().clamp(0.0, 3.0) as u8;
                at += 1;
                let (num_points, num_color_sets) = match (kind_int, flag) {
                    (6, 0) => (12, 4),
                    (6, _) => (8, 2),
                    (7, 0) => (16, 4),
                    (7, _) => (12, 2),
                    _ => return None,
                };
                let mut coords = Vec::with_capacity(num_points);
                for _ in 0..num_points {
                    let x = *numbers.get(at)?;
                    let y = *numbers.get(at + 1)?;
                    at += 2;
                    coords.push((x, y));
                }
                let color_len = num_color_sets * components;
                let colors = numbers.get(at..at + color_len)?.to_vec();
                at += color_len;
                records.push(Record::Patch {
                    flag,
                    coords,
                    colors,
                });
            }
            _ => return None,
        }
    }
    if records.is_empty() {
        return None;
    }

    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut c_min = vec![f64::INFINITY; components];
    let mut c_max = vec![f64::NEG_INFINITY; components];
    let mut update_coord = |x: f64, y: f64| {
        x_min = x_min.min(x);
        x_max = x_max.max(x);
        y_min = y_min.min(y);
        y_max = y_max.max(y);
    };
    let mut update_colors = |colors: &[f64]| {
        for (i, &c) in colors.iter().enumerate() {
            let slot = i % components;
            c_min[slot] = c_min[slot].min(c);
            c_max[slot] = c_max[slot].max(c);
        }
    };
    for rec in &records {
        match rec {
            Record::Vertex { x, y, colors, .. } => {
                update_coord(*x, *y);
                update_colors(colors);
            }
            Record::Patch { coords, colors, .. } => {
                for &(x, y) in coords {
                    update_coord(x, y);
                }
                update_colors(colors);
            }
        }
    }

    let fix_range = |lo: f64, hi: f64| {
        let lo = if lo == 0.0 { 0.0 } else { lo };
        let hi = if hi == 0.0 { 0.0 } else { hi };
        if hi <= lo { (lo, lo + 1.0) } else { (lo, hi) }
    };
    let (x_min, x_max) = fix_range(x_min, x_max);
    let (y_min, y_max) = fix_range(y_min, y_max);
    let mut decode = Vec::with_capacity(4 + 2 * components);
    decode.extend_from_slice(&[x_min, x_max, y_min, y_max]);
    let mut c_ranges = Vec::with_capacity(components);
    for i in 0..components {
        let (lo, hi) = fix_range(c_min[i], c_max[i]);
        c_ranges.push((lo, hi));
        decode.extend_from_slice(&[lo, hi]);
    }

    let quant_u32 = |v: f64, lo: f64, hi: f64| -> u32 {
        (((v - lo) / (hi - lo)).clamp(0.0, 1.0) * f64::from(u32::MAX)).round() as u32
    };
    let quant_u16 = |v: f64, lo: f64, hi: f64| -> u16 {
        (((v - lo) / (hi - lo)).clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16
    };

    let mut out = Vec::new();
    for rec in records {
        match rec {
            Record::Vertex { flag, x, y, colors } => {
                if let Some(flag) = flag {
                    out.push(flag);
                }
                out.extend_from_slice(&quant_u32(x, x_min, x_max).to_be_bytes());
                out.extend_from_slice(&quant_u32(y, y_min, y_max).to_be_bytes());
                for (i, c) in colors.into_iter().enumerate() {
                    let (lo, hi) = c_ranges[i % components];
                    out.extend_from_slice(&quant_u16(c, lo, hi).to_be_bytes());
                }
            }
            Record::Patch {
                flag,
                coords,
                colors,
            } => {
                out.push(flag);
                for (x, y) in coords {
                    out.extend_from_slice(&quant_u32(x, x_min, x_max).to_be_bytes());
                    out.extend_from_slice(&quant_u32(y, y_min, y_max).to_be_bytes());
                }
                for (i, c) in colors.into_iter().enumerate() {
                    let (lo, hi) = c_ranges[i % components];
                    out.extend_from_slice(&quant_u16(c, lo, hi).to_be_bytes());
                }
            }
        }
    }
    Some((out, decode, has_flag))
}

fn lab_to_rgb([l, a, b]: [f64; 3]) -> [f64; 3] {
    let m = (l + 16.0) / 116.0;
    let curve = |v: f64| {
        if v >= 6.0 / 29.0 {
            v * v * v
        } else {
            108.0 / 841.0 * (v - 4.0 / 29.0)
        }
    };
    let [x, y, z] = [
        0.9505 * curve(m + a / 500.0),
        curve(m),
        1.089 * curve(m - b / 200.0),
    ];
    let gamma = |v: f64| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.003_130_8 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    [
        gamma(3.2406 * x - 1.5372 * y - 0.4986 * z),
        gamma(-0.9689 * x + 1.8758 * y + 0.0415 * z),
        gamma(0.0557 * x - 0.2040 * y + 1.0570 * z),
    ]
}
