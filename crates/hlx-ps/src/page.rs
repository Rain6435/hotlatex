//! Pages of a document whose PostScript draws around, under and through its text.
//!
//! `dvips` turns a page into one program, in which code of packages such as PSTricks stands between
//! commands that show text. Here, the program has a mark for each piece of text instead. The result
//! says what the program draws before and after each piece, and in which state it left the page for it.

use crate::FontSource;
use crate::budget;
use crate::interpreter::Interpreter;
use crate::matrix::Point;
use crate::object::{Key, Object, Res, Signal, Value};
use crate::output::{Drawing, write_clips, write_paint};
use crate::stream::File;

/// A comment between parts of the program. After an error, the page goes on behind the next one.
pub const PART_END: &[u8] = b"\n%hlx@part\n";

/// Marks with links and other notes that a page may have.
const MAX_NOTES: usize = 100_000;
/// Depth of arrays and dictionaries in notes.
const MAX_DEPTH: usize = 20;

/// What a program did with its page.
#[derive(Debug, Clone, Default)]
pub struct Page {
    /// From the bottom to the top.
    pub layers: Vec<Layer>,
    /// What the program told the PDF writer with `pdfmark`.
    pub notes: Vec<Note>,
    /// What the page lacks.
    pub warnings: Vec<String>,
    /// Whether the program was stopped because it took too much time or memory.
    pub is_cut: bool,
}

/// Part of a [`Page`].
#[derive(Debug, Clone, PartialEq)]
pub enum Layer {
    /// Operators for the content of a PDF page, which need no resources.
    Operators(String),
    /// A PDF file whose page has this part.
    Picture(Vec<u8>),
    /// The place of `number hlx@content` in the program.
    Content {
        /// The number.
        number: usize,
        /// From the coordinates of the program to points on the page.
        matrix: [f64; 6],
        /// Operators for the content of a PDF page that choose the colour.
        paint: String,
        /// Such operators for the clips.
        clips: String,
    },
}

/// A `pdfmark`.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// What it is about, such as `ANN`.
    pub kind: String,
    /// Names, and values as PDF writes them. Values without a name have an empty one.
    pub entries: Vec<(String, String)>,
    /// From the coordinates of the program to points on the page.
    pub matrix: [f64; 6],
    /// The current point, in points on the page.
    pub point: Option<[f64; 2]>,
}

/// What [`run_page`] collects on the way.
#[derive(Default)]
pub(crate) struct Record {
    pub(crate) is_cut: bool,
    layers: Vec<Layer>,
    notes: Vec<Note>,
}

/// Runs the program of a page with the given width and height in points.
///
/// `number hlx@content` in the program stands for content that the caller draws. Where the program
/// has changed the meaning of `show`, `procedure number hlx@text` runs the procedure instead, which
/// has to show the same text.
#[must_use]
pub fn run_page(program: &[u8], size: [f64; 2], fonts: &dyn FontSource) -> Page {
    budget::reset();
    let area = [0.0, 0.0, size[0], size[1]];
    let mut interpreter = Interpreter::new(fonts, area);
    interpreter.page = Some(Record::default());
    interpreter.run_page(program)
}

impl Interpreter<'_> {
    fn run_page(mut self, program: &[u8]) -> Page {
        let file = File::new(program.to_vec());
        while self.run_file(&file) {
            let rest = program.get(file.position()..).unwrap_or_default();
            let end = rest
                .windows(PART_END.len())
                .position(|part| part == PART_END);
            // The comment itself does nothing, but its beginning may be read already.
            let Some(end) = end else {
                break;
            };
            if file.seek(file.position() + end + 1).is_err() {
                break;
            }
        }
        self.end_layer();
        let record = self.page.take().unwrap_or_default();
        Page {
            layers: record.layers,
            notes: record.notes,
            is_cut: record.is_cut,
            warnings: self.clean_up(),
        }
    }

    fn end_layer(&mut self) {
        let drawing = self.output.take_drawing(self.area);
        let Some(record) = &mut self.page else {
            return;
        };
        match drawing {
            Some(Drawing::Operators(content)) => record.layers.push(Layer::Operators(content)),
            Some(Drawing::File(pdf)) => record.layers.push(Layer::Picture(pdf)),
            None => {}
        }
    }

    /// `number hlx@content`
    pub(crate) fn place_content(&mut self) -> Res {
        let number = self.pop_size()?;
        if !self.can_draw() || self.page.is_none() {
            return Ok(());
        }
        self.end_layer();
        let mut paint = String::new();
        write_paint(&mut paint, &self.state.final_paint(), false);
        let clips = write_clips(self.state.clip.as_ref());
        self.output.check_size()?;
        self.output.count(clips.len() + 200);
        let matrix = self.state.ctm.0;
        if let Some(record) = &mut self.page {
            record.layers.push(Layer::Content {
                number,
                matrix,
                paint,
                clips,
            });
        }
        Ok(())
    }

    /// `procedure number hlx@text`
    pub(crate) fn place_text(&mut self) -> Res {
        let show = self.name("show");
        let usual = self.system.name(show);
        let is_usual = match (self.lookup(show), usual) {
            (Some(now), Some(usual)) => now.same(&usual),
            _ => false,
        };
        if is_usual {
            self.place_content()?;
            self.pop()?;
            return Ok(());
        }
        self.pop()?;
        let procedure = self.pop_procedure()?;
        self.execute(procedure)
    }

    /// `[ key value ... kind pdfmark`
    pub(crate) fn pdf_mark(&mut self) -> Res {
        let mut objects = self.pop_to_mark()?;
        let Some(kind) = objects.pop().and_then(|kind| kind.as_name()) else {
            return Err(crate::object::TYPE_CHECK);
        };
        let kind = self.names.text(kind);
        let mut entries = Vec::new();
        let mut objects = objects.into_iter().peekable();
        while let Some(object) = objects.next() {
            let key = object.as_name().filter(|_| !object.exec);
            let (key, value) = match (key, objects.peek()) {
                (Some(key), Some(_)) => (self.names.text(key), objects.next().unwrap_or(object)),
                _ => (String::new(), object),
            };
            let mut text = String::new();
            self.write_value(&mut text, &value, 0)?;
            entries.push((key, text));
        }
        let matrix = self.state.ctm.0;
        let point = self.state.current.map(|Point { x, y }| [x, y]);
        let size: usize = entries.iter().map(|(a, b)| a.len() + b.len() + 48).sum();
        self.output.count(size + 200);
        self.output.check_size()?;
        if let Some(record) = &mut self.page
            && record.notes.len() < MAX_NOTES
        {
            record.notes.push(Note {
                kind,
                entries,
                matrix,
                point,
            });
        }
        Ok(())
    }

    /// Writes a value as PDF has it.
    fn write_value(&mut self, out: &mut String, object: &Object, depth: usize) -> Res {
        use std::fmt::Write as _;

        self.spend(1)?;
        if depth > MAX_DEPTH {
            return Err(Signal::Error("limitcheck"));
        }
        match &object.value {
            Value::Bool(value) => {
                let _ = write!(out, "{value} ");
            }
            Value::Int(_) | Value::Real(_) => {
                crate::output::write_number(out, object.as_number().unwrap_or(0.0));
            }
            Value::Name(name) => {
                out.push('/');
                for byte in self.names.text(*name).bytes() {
                    if byte.is_ascii_graphic() && !b"#()<>[]{}/%".contains(&byte) {
                        out.push(char::from(byte));
                    } else {
                        let _ = write!(out, "#{byte:02x}");
                    }
                }
                out.push(' ');
            }
            Value::Str(text) => {
                out.push('(');
                for byte in text.bytes() {
                    match byte {
                        b'(' | b')' | b'\\' => out.extend(['\\', char::from(byte)]),
                        b' '..=b'~' => out.push(char::from(byte)),
                        _ => {
                            let _ = write!(out, "\\{byte:03o}");
                        }
                    }
                }
                out.push(')');
            }
            // `{Catalog}` is the name of an object.
            Value::Array(array) if object.exec => {
                out.push('{');
                for item in array.items() {
                    if let Some(name) = item.as_name() {
                        out.push_str(&self.names.text(name));
                    }
                }
                out.push('}');
            }
            Value::Array(array) => {
                out.push('[');
                for item in array.items() {
                    self.write_value(out, &item, depth + 1)?;
                }
                out.push(']');
            }
            Value::Dict(dict) => {
                let mut entries: Vec<(String, Object)> = Vec::new();
                for (key, value) in dict.0.borrow().iter() {
                    if let Key::Name(name) = key {
                        entries.push((self.names.text(*name), value.clone()));
                    }
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                out.push_str("<<");
                for (key, value) in entries {
                    let key = Object::new(Value::Name(self.names.intern(key.as_bytes())));
                    self.write_value(out, &key, depth + 1)?;
                    self.write_value(out, &value, depth + 1)?;
                }
                out.push_str(">>");
            }
            _ => out.push_str("null "),
        }
        Ok(())
    }
}
