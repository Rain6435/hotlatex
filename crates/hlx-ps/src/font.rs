//! Fonts and text.

use std::rc::Rc;

use crate::budget::Charge;
use crate::charstring::{Parts, outline};
use crate::graphics::{GState, Segment};
use crate::interpreter::Interpreter;
use crate::matrix::{Matrix, Point};
use crate::object::{
    Array, Atom, Dict, Key, Names, Object, RANGE_CHECK, Res, Signal, TYPE_CHECK, Value,
};
use crate::output::Glyph;
use crate::stream::{File, decrypt};

/// Type of the fonts from [`crate::FontSource::page_glyph`], which no other font has.
const PAGE_FONT: f64 = 200.0;

const INVALID_FONT: Signal = Signal::Error("invalidfont");

/// Fonts in composite fonts that are followed.
const MAX_FONT_DEPTH: usize = 5;

/// Glyph names of the codes from 32 to 126 in ASCII.
const ASCII: &str = "space exclam quotedbl numbersign dollar percent ampersand quotesingle parenleft \
parenright asterisk plus comma hyphen period slash zero one two three four five six seven eight nine \
colon semicolon less equal greater question at A B C D E F G H I J K L M N O P Q R S T U V W X Y Z \
bracketleft backslash bracketright asciicircum underscore grave a b c d e f g h i j k l m n o p q r s \
t u v w x y z braceleft bar braceright asciitilde";

/// Names from 161 on in StandardEncoding, with `-` for codes without a glyph.
const STANDARD: &str = "exclamdown cent sterling fraction yen florin section currency quotesingle \
quotedblleft guillemotleft guilsinglleft guilsinglright fi fl - endash dagger daggerdbl \
periodcentered - paragraph bullet quotesinglbase quotedblbase quotedblright guillemotright ellipsis \
perthousand - questiondown - grave acute circumflex tilde macron breve dotaccent dieresis - ring \
cedilla - hungarumlaut ogonek caron emdash - - - - - - - - - - - - - - - - AE - ordfeminine - - - - \
Lslash Oslash OE ordmasculine - - - - - ae - - - dotlessi - - lslash oslash oe germandbls";

/// Names from 144 on in ISOLatin1Encoding.
const LATIN1: &str = "dotlessi grave acute circumflex tilde macron breve dotaccent dieresis - ring \
cedilla - hungarumlaut ogonek caron space exclamdown cent sterling currency yen brokenbar section \
dieresis copyright ordfeminine guillemotleft logicalnot hyphen registered macron degree plusminus \
twosuperior threesuperior acute mu paragraph periodcentered cedilla onesuperior ordmasculine \
guillemotright onequarter onehalf threequarters questiondown Agrave Aacute Acircumflex Atilde \
Adieresis Aring AE Ccedilla Egrave Eacute Ecircumflex Edieresis Igrave Iacute Icircumflex Idieresis \
Eth Ntilde Ograve Oacute Ocircumflex Otilde Odieresis multiply Oslash Ugrave Uacute Ucircumflex \
Udieresis Yacute Thorn germandbls agrave aacute acircumflex atilde adieresis aring ae ccedilla egrave \
eacute ecircumflex edieresis igrave iacute icircumflex idieresis eth ntilde ograve oacute ocircumflex \
otilde odieresis divide oslash ugrave uacute ucircumflex udieresis yacute thorn ydieresis";

/// Characters of other names.
const CHARACTERS: &str = "minus − quoteright ’ quoteleft ‘ quotedblleft “ quotedblright ” endash – \
emdash — bullet • fi fi fl fl ff ff ffi ffi ffl ffl fraction ⁄ florin ƒ dagger † daggerdbl ‡ \
guilsinglleft ‹ guilsinglright › quotesinglbase ‚ quotedblbase „ ellipsis … perthousand ‰ Lslash Ł \
lslash ł OE Œ oe œ dotlessi ı Alpha Α Beta Β Gamma Γ Delta Δ Epsilon Ε Zeta Ζ Eta Η Theta Θ Iota Ι \
Kappa Κ Lambda Λ Mu Μ Nu Ν Xi Ξ Omicron Ο Pi Π Rho Ρ Sigma Σ Tau Τ Upsilon Υ Phi Φ Chi Χ Psi Ψ \
Omega Ω alpha α beta β gamma γ delta δ epsilon ε zeta ζ eta η theta θ iota ι kappa κ lambda λ nu ν \
xi ξ omicron ο pi π rho ρ sigma σ sigma1 ς tau τ upsilon υ phi φ phi1 ϕ chi χ psi ψ omega ω \
omega1 ϖ theta1 ϑ infinity ∞ partialdiff ∂ integral ∫ summation ∑ product ∏ radical √ lessequal ≤ \
greaterequal ≥ notequal ≠ equivalence ≡ approxequal ≈ similar ∼ proportional ∝ arrowright → \
arrowleft ← arrowup ↑ arrowdown ↓ element ∈ gradient ∇ angle ∠ perpendicular ⊥ Euro € Scaron Š \
scaron š Zcaron Ž zcaron ž trademark ™";

/// File of each standard font in regular, bold, italic and bold italic.
const FAMILIES: &[(&[&str], [&str; 4])] = &[
    (
        &["helveticanarrow", "arialnarrow"],
        ["uhvr8ac", "uhvb8ac", "uhvro8ac", "uhvbo8ac"],
    ),
    (
        &["helvetica", "arial", "nimbussan", "swiss", "sans"],
        ["uhvr8a", "uhvb8a", "uhvro8a", "uhvbo8a"],
    ),
    (
        &["courier", "nimbusmon", "mono", "typewriter", "fixed"],
        ["ucrr8a", "ucrb8a", "ucrro8a", "ucrbo8a"],
    ),
    (&["symbol", "standardsym"], ["usyr", "usyr", "usyr", "usyr"]),
    (&["dingbats"], ["uzdr", "uzdr", "uzdr", "uzdr"]),
    (
        &["palatino", "urwpalladio"],
        ["uplr8a", "uplb8a", "uplri8a", "uplbi8a"],
    ),
    (
        &["newcentury", "centuryschl", "schoolbook"],
        ["uncr8a", "uncb8a", "uncri8a", "uncbi8a"],
    ),
    (&["bookman"], ["ubkl8a", "ubkd8a", "ubkli8a", "ubkdi8a"]),
    (
        &["avantgarde", "urwgothic"],
        ["uagk8a", "uagd8a", "uagko8a", "uagdo8a"],
    ),
    (&["chancery"], ["uzcmi8a", "uzcmi8a", "uzcmi8a", "uzcmi8a"]),
    (
        &["times", "nimbusrom", "roman", "serif"],
        ["utmr8a", "utmb8a", "utmri8a", "utmbi8a"],
    ),
];

fn encoding(names: &mut Names, first: usize, others: &str) -> Vec<Object> {
    let missing = names.intern(b".notdef");
    let mut codes = vec![Object::new(Value::Name(missing)); 256];
    let ascii = ASCII.split_ascii_whitespace().enumerate();
    let ascii = ascii.map(|(at, name)| (32 + at, name));
    let others = others.split_ascii_whitespace().enumerate();
    let others = others.map(|(at, name)| (first + at, name));
    for (code, name) in ascii.chain(others) {
        if name != "-"
            && let Some(slot) = codes.get_mut(code)
        {
            *slot = Object::new(Value::Name(names.intern(name.as_bytes())));
        }
    }
    codes
}

pub(crate) fn standard_encoding(names: &mut Names) -> Vec<Object> {
    let mut codes = encoding(names, 161, STANDARD);
    codes[39] = Object::new(Value::Name(names.intern(b"quoteright")));
    codes[96] = Object::new(Value::Name(names.intern(b"quoteleft")));
    codes
}

pub(crate) fn latin1_encoding(names: &mut Names) -> Vec<Object> {
    let mut codes = encoding(names, 144, LATIN1);
    codes[39] = Object::new(Value::Name(names.intern(b"quoteright")));
    codes[96] = Object::new(Value::Name(names.intern(b"quoteleft")));
    codes[45] = Object::new(Value::Name(names.intern(b"minus")));
    codes
}

/// The text that a glyph with this name stands for, or nothing.
fn text_of(name: &str) -> String {
    let base = name.split_once('.').map_or(name, |(base, _)| base);
    if base.len() == 1 {
        return base.to_owned();
    }
    let index = |list: &str, first: u32| {
        let at = list
            .split_ascii_whitespace()
            .position(|known| known == base)?;
        char::from_u32(first + u32::try_from(at).ok()?)
    };
    if let Some(found) = index(ASCII, 32).or_else(|| {
        // The accents before 160 have no place in Latin-1.
        index(LATIN1, 144).filter(|found| u32::from(*found) >= 160)
    }) {
        return found.to_string();
    }
    let mut pairs = CHARACTERS.split_ascii_whitespace();
    while let Some((known, text)) = pairs.next().zip(pairs.next()) {
        if known == base {
            return text.to_owned();
        }
    }
    let digits = base.strip_prefix("uni").or_else(|| base.strip_prefix('u'));
    let code = digits.filter(|digits| matches!(digits.len(), 4..=6));
    let code = code.and_then(|digits| u32::from_str_radix(digits, 16).ok());
    code.and_then(char::from_u32)
        .map_or(String::new(), String::from)
}

/// File name of the standard font that is most like the font `name`, and whether it is a close one.
fn standard_file(name: &str) -> (String, bool) {
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let is_bold = has(&["bold", "demi", "black", "heavy"]);
    let is_italic = has(&["italic", "oblique", "kursiv"]);
    let family = FAMILIES.iter().find(|(words, _)| has(words));
    let (_, files) = family.unwrap_or(&FAMILIES[1]);
    let file = files[usize::from(is_bold) + 2 * usize::from(is_italic)];
    (format!("{file}.pfb"), family.is_some())
}

/// Joins the segments of a `.pfb` file.
fn unpack_pfb(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.first() != Some(&0x80) {
        return bytes;
    }
    let mut result = Vec::with_capacity(bytes.len());
    let mut rest = bytes.as_slice();
    while let [0x80, 1 | 2, a, b, c, d, tail @ ..] = rest {
        let length = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
        let (part, after) = tail.split_at(length.min(tail.len()));
        result.extend(part);
        rest = after;
    }
    result
}

struct FontParts {
    subroutines: Option<Array>,
    glyphs: Dict,
    standard: Option<Array>,
    /// Random bytes at the start of each program, or `None` without encryption.
    skip: Option<usize>,
}

impl FontParts {
    fn program(&self, object: &Object) -> Option<Vec<u8>> {
        let bytes = object.as_bytes()?;
        Some(match self.skip {
            Some(skip) => decrypt(&bytes, 4330, skip),
            None => bytes,
        })
    }
}

impl Parts for FontParts {
    fn subroutine(&self, index: usize) -> Option<Vec<u8>> {
        self.program(&self.subroutines.as_ref()?.get(index)?)
    }

    fn standard_glyph(&self, code: u8) -> Option<Vec<u8>> {
        let name = self.standard.as_ref()?.get(usize::from(code))?.as_name()?;
        self.program(&self.glyphs.name(name)?)
    }
}

/// Collects the outline of a TrueType glyph.
struct Collector {
    path: Vec<Segment>,
    scale: f64,
    last: Point,
}

impl Collector {
    fn point(&self, x: f32, y: f32) -> Point {
        Point {
            x: f64::from(x) * self.scale,
            y: f64::from(y) * self.scale,
        }
    }
}

impl ttf_parser::OutlineBuilder for Collector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.last = self.point(x, y);
        self.path.push(Segment::Move(self.last));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.last = self.point(x, y);
        self.path.push(Segment::Line(self.last));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (from, middle, to) = (self.last, self.point(x1, y1), self.point(x, y));
        let near = |end: Point| Point {
            x: end.x + (middle.x - end.x) * 2.0 / 3.0,
            y: end.y + (middle.y - end.y) * 2.0 / 3.0,
        };
        self.path.push(Segment::Curve(near(from), near(to), to));
        self.last = to;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (a, b, c) = (self.point(x1, y1), self.point(x2, y2), self.point(x, y));
        self.path.push(Segment::Curve(a, b, c));
        self.last = c;
    }

    fn close(&mut self) {
        self.path.push(Segment::Close);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Show,
    /// Only moves the current point.
    Measure,
    /// Adds the outlines to the path.
    Outline,
}

/// What the variants of `show` add to the advance of characters.
#[derive(Default)]
pub(crate) struct Spacing {
    /// For all characters.
    pub(crate) each: (f64, f64),
    /// For one of them.
    pub(crate) one: Option<(i64, (f64, f64))>,
    /// In place of the advances of the font.
    pub(crate) advances: Option<Vec<(f64, f64)>>,
    /// Runs between two characters, with their codes.
    pub(crate) between: Option<Object>,
}

/// A character of a string: its font and code there.
struct Character {
    font: Dict,
    code: u8,
    /// Matrix of the composite font around the font.
    outer: Matrix,
}

impl Interpreter<'_> {
    // ----- Finding fonts --------------------------------------------------------------------

    pub(crate) fn find_font(&mut self, key: &Object) -> Res<Object> {
        let key = self.key_of(key)?;
        if let Some(font) = self.fonts.get(key) {
            return Ok(font);
        }
        let Key::Name(name) = key else {
            return Err(INVALID_FONT);
        };
        let name = self.names.text(name);
        let (file, is_close) = standard_file(&name);
        let file_key = Key::Name(self.name(&format!("hlx@{file}")));
        if self.fonts.get(file_key).is_none() {
            let Some(bytes) = self.font_files.load(&file) else {
                self.warn(format!("font {name} is missing, and so is its text"));
                return self.empty_font(key);
            };
            let last = Key::Name(self.name("hlx@font"));
            self.fonts.remove(last);
            let program = File::new(unpack_pfb(bytes));
            let program = Object::executable(Value::File(program));
            let (height, dicts) = (self.stack.len(), self.dicts.len());
            // The program needs the usual meaning of all names.
            let user = self.dicts.split_off(3.min(self.dicts.len()));
            let scratch = self.new_dict()?;
            self.dicts.push(scratch);
            let logging = self.stop_logging();
            let result = self.call(&program);
            self.start_logging(logging);
            self.dicts.truncate(3);
            self.dicts.extend(user);
            debug_assert!(self.dicts.len() == dicts);
            self.stack.truncate(height);
            if let Err(signal @ (Signal::Limit | Signal::Quit)) = result {
                return Err(signal);
            }
            let Some(font) = self.fonts.get(last) else {
                self.warn(format!("font file {file} is damaged"));
                return self.empty_font(key);
            };
            self.fonts.put(file_key, font);
        }
        if !is_close {
            self.warn(format!(
                "font {name} is not part of the figure; its text looks different"
            ));
        }
        let font = self.fonts.get(file_key).ok_or(INVALID_FONT)?;
        let copy = font.as_dict().ok_or(INVALID_FONT)?.copy();
        let font_name = self.name("FontName");
        copy.put(Key::Name(font_name), self.object_of(key));
        let font = Object::new(Value::Dict(copy));
        self.fonts.put(key, font.clone());
        Ok(font)
    }

    /// A font whose glyphs are all missing.
    fn empty_font(&mut self, key: Key) -> Res<Object> {
        let font = self.new_dict()?;
        let glyphs = self.new_dict()?;
        let standard = self.name("StandardEncoding");
        let standard = self.system.name(standard).ok_or(INVALID_FONT)?;
        let private = self.new_dict()?;
        for (name, value) in [
            ("FontType", Object::int(1)),
            (
                "FontMatrix",
                Object::numbers(&[0.001, 0.0, 0.0, 0.001, 0.0, 0.0]),
            ),
            ("FontBBox", Object::numbers(&[0.0; 4])),
            ("Encoding", standard),
            ("CharStrings", Object::new(Value::Dict(glyphs))),
            ("Private", Object::new(Value::Dict(private))),
            ("FontName", self.object_of(key)),
        ] {
            let name = self.name(name);
            font.put(Key::Name(name), value);
        }
        let font = Object::new(Value::Dict(font));
        self.fonts.put(key, font.clone());
        Ok(font)
    }

    pub(crate) fn define_font(&mut self, key: &Object, font: Object) -> Res<Object> {
        let key = self.key_of(key)?;
        let dict = font.as_dict().ok_or(TYPE_CHECK)?;
        let id = self.name("FID");
        dict.put(Key::Name(id), Object::int(1));
        let fonts = self.fonts.clone();
        self.define(&fonts, key, Some(font.clone()))?;
        // The last one, for `find_font`.
        let last = self.name("hlx@font");
        self.fonts.put(Key::Name(last), font.clone());
        Ok(font)
    }

    pub(crate) fn make_font(&mut self, font: &Dict, matrix: Matrix) -> Res<Dict> {
        self.reserve(font.len())?;
        let copy = font.copy();
        let name = self.name("FontMatrix");
        let own = self.font_matrix(font);
        copy.put(Key::Name(name), Object::numbers(&own.then(matrix).0));
        Ok(copy)
    }

    fn font_matrix(&mut self, font: &Dict) -> Matrix {
        let matrix = self.entry(font, "FontMatrix").and_then(|m| m.as_numbers());
        matrix
            .and_then(|matrix| Matrix::from_slice(&matrix))
            .unwrap_or(Matrix::IDENTITY)
    }

    // ----- Showing text ---------------------------------------------------------------------

    /// Splits a string into characters, which composite fonts take from several fonts.
    fn characters(
        &mut self,
        font: &Dict,
        bytes: &[u8],
        outer: Matrix,
        depth: usize,
    ) -> Res<Vec<Character>> {
        if self.number_entry(font, "FontType") != Some(0.0) {
            let character = |code: &u8| Character {
                font: font.clone(),
                code: *code,
                outer,
            };
            return Ok(bytes.iter().map(character).collect());
        }
        if depth > MAX_FONT_DEPTH {
            return Err(INVALID_FONT);
        }
        let matrix = self.font_matrix(font).then(outer);
        let kind = self.number_entry(font, "FMapType").unwrap_or(0.0) as i64;
        let fonts = self.entry(font, "FDepVector").ok_or(INVALID_FONT)?;
        let fonts = fonts.as_array().ok_or(INVALID_FONT)?.items();
        let encoding = self.entry(font, "Encoding").and_then(|e| e.as_numbers());
        // Runs of bytes for one of the fonts.
        let mut parts: Vec<(usize, Vec<u8>)> = Vec::new();
        match kind {
            2 => {
                for pair in bytes.as_chunks::<2>().0 {
                    parts.push((usize::from(pair[0]), vec![pair[1]]));
                }
            }
            4 => parts.extend(bytes.iter().map(|b| (usize::from(b >> 7), vec![b & 0x7f]))),
            5 => {
                for pair in bytes.as_chunks::<2>().0 {
                    let code = u16::from_be_bytes([pair[0], pair[1]]);
                    parts.push((usize::from(code >> 7), vec![(code & 0x7f) as u8]));
                }
            }
            3 => {
                let escape = self.number_entry(font, "EscChar").unwrap_or(255.0) as u8;
                let mut index = 0;
                let mut bytes = bytes.iter();
                while let Some(byte) = bytes.next() {
                    if *byte == escape {
                        index = usize::from(bytes.next().copied().unwrap_or(0));
                    } else {
                        parts.push((index, vec![*byte]));
                    }
                }
            }
            _ => {
                self.warn("text in a composite font is missing".to_owned());
                return Ok(Vec::new());
            }
        }
        let mut characters = Vec::new();
        for (index, bytes) in parts {
            let index = match &encoding {
                Some(encoding) => encoding.get(index).map_or(usize::MAX, |at| *at as usize),
                None => index,
            };
            let font = fonts.get(index).and_then(Object::as_dict).cloned();
            let font = font.ok_or(RANGE_CHECK)?;
            characters.extend(self.characters(&font, &bytes, matrix, depth + 1)?);
        }
        Ok(characters)
    }

    pub(crate) fn show(&mut self, bytes: &[u8], spacing: &Spacing, mode: Mode) -> Res {
        let font = self.state.font.clone().ok_or(INVALID_FONT)?;
        self.state.current()?;
        self.spend(bytes.len())?;
        self.check_room(bytes.len() * size_of::<Character>())?;
        let characters = self.characters(&font, bytes, Matrix::IDENTITY, 0)?;
        let count = characters.len();
        for (index, character) in characters.iter().enumerate() {
            let encoding = self.entry(&character.font, "Encoding");
            let encoding = encoding.as_ref().and_then(Object::as_array);
            let name = encoding.and_then(|codes| codes.get(usize::from(character.code)));
            let advance = self.show_glyph(character, name.as_ref(), mode)?;
            let ctm = self.state.ctm;
            let mut advance = match spacing.advances.as_ref().and_then(|list| list.get(index)) {
                Some((x, y)) => ctm.apply_vector(*x, *y),
                None => advance,
            };
            let mut add = |(x, y): (f64, f64)| {
                let more = ctm.apply_vector(x, y);
                advance.x += more.x;
                advance.y += more.y;
            };
            add(spacing.each);
            if let Some((code, more)) = spacing.one
                && code == i64::from(character.code)
            {
                add(more);
            }
            self.advance(advance, mode)?;
            if let Some(between) = &spacing.between
                && index + 1 < count
            {
                self.push_int(i64::from(character.code))?;
                self.push_int(i64::from(characters[index + 1].code))?;
                self.call(between)?;
            }
        }
        Ok(())
    }

    /// Calls `body` with the code and width of each character, while its font is the current one.
    pub(crate) fn show_characters(&mut self, bytes: &[u8], body: &Object) -> Res {
        let font = self.state.font.clone().ok_or(INVALID_FONT)?;
        for character in self.characters(&font, bytes, Matrix::IDENTITY, 0)? {
            let mut inner = character.font.clone();
            if character.outer != Matrix::IDENTITY {
                inner = self.make_font(&inner, character.outer)?;
            }
            let encoding = self.entry(&inner, "Encoding");
            let encoding = encoding.as_ref().and_then(Object::as_array);
            let name = encoding.and_then(|codes| codes.get(usize::from(character.code)));
            let current = self.state.current;
            self.state.current = Some(Point { x: 0.0, y: 0.0 });
            let advance = self.show_glyph(&character, name.as_ref(), Mode::Measure);
            self.state.current = current;
            let advance = advance?;
            let inverse = self.state.ctm.inverse();
            let inverse = inverse.ok_or(Signal::Error("undefinedresult"))?;
            let width = inverse.apply_vector(advance.x, advance.y);
            self.state.font = Some(inner);
            self.push_int(i64::from(character.code))?;
            self.push_number(width.x)?;
            self.push_number(width.y)?;
            let result = self.call(body);
            self.state.font = Some(font.clone());
            match result {
                Err(Signal::Exit) => return Ok(()),
                result => result?,
            }
        }
        Ok(())
    }

    fn advance(&mut self, by: Point, mode: Mode) -> Res {
        let from = self.state.current()?;
        let to = Matrix::IDENTITY.checked(from.x + by.x, from.y + by.y)?;
        if mode == Mode::Show {
            self.state.move_to(to);
        } else {
            self.state.current = Some(to);
        }
        Ok(())
    }

    /// Shows one glyph by its name, or by its number for fonts that have those.
    pub(crate) fn show_name(&mut self, name: &Object, mode: Mode) -> Res {
        let font = self.state.font.clone().ok_or(INVALID_FONT)?;
        let character = Character {
            font,
            code: 0,
            outer: Matrix::IDENTITY,
        };
        let advance = self.show_glyph(&character, Some(name), mode)?;
        self.advance(advance, mode)
    }

    fn show_glyph(
        &mut self,
        character: &Character,
        name: Option<&Object>,
        mode: Mode,
    ) -> Res<Point> {
        self.spend(4)?;
        let Character { font, code, outer } = character;
        let origin = self.state.current()?;
        let matrix = self.font_matrix(font).then(*outer).then(self.state.ctm);
        let shift = self.font_matrix(font).then(*outer).0;
        let shift = self.state.ctm.apply_vector(shift[4], shift[5]);
        let [a, b, c, d, ..] = matrix.0;
        let matrix = Matrix([a, b, c, d, origin.x + shift.x, origin.y + shift.y]);
        let kind = self.number_entry(font, "FontType").ok_or(INVALID_FONT)?;
        if kind == 3.0 {
            return self.run_glyph(font, *code, name, matrix, mode);
        }
        let Some(name) = name else {
            return Ok(Point { x: 0.0, y: 0.0 });
        };
        let glyph = match kind {
            1.0 => self.type1_glyph(font, name)?,
            42.0 => self.truetype_glyph(font, name)?,
            PAGE_FONT => self.page_glyph(font, name)?,
            _ => {
                self.warn(format!("text in a font of type {kind} is missing"));
                return Ok(Point { x: 0.0, y: 0.0 });
            }
        };
        let matrix = if kind == 42.0 {
            Matrix([0.001, 0.0, 0.0, 0.001, 0.0, 0.0]).then(matrix)
        } else {
            matrix
        };
        let outline = || {
            glyph.path.iter().map(|segment| {
                let map = |point: Point| matrix.apply(point.x, point.y);
                match *segment {
                    Segment::Move(point) => Segment::Move(map(point)),
                    Segment::Line(point) => Segment::Line(map(point)),
                    Segment::Curve(a, b, c) => Segment::Curve(map(a), map(b), map(c)),
                    Segment::Close => Segment::Close,
                }
            })
        };
        match mode {
            Mode::Show if self.can_draw() && !glyph.path.is_empty() => {
                if self.number_entry(font, "PaintType") == Some(2.0) {
                    let width = self.number_entry(font, "StrokeWidth").unwrap_or(0.0);
                    let scale = matrix.uniform_scale().unwrap_or(0.0);
                    let mut pen = GState::new(Object::new(Value::Null));
                    pen.clip.clone_from(&self.state.clip);
                    pen.paint = self.state.final_paint();
                    pen.line_width = width * scale;
                    pen.path = outline().collect();
                    self.output.stroke(&pen)?;
                } else {
                    self.output.show(&self.state, &glyph, matrix)?;
                }
            }
            Mode::Outline => {
                self.reserve(glyph.path.len())?;
                self.state.path.extend(outline());
            }
            _ => {}
        }
        let mut width = glyph.width;
        if let Some(metrics) = self.entry(font, "Metrics")
            && let Some(metrics) = metrics.as_dict()
        {
            let key = self.key_of(name)?;
            let own = metrics
                .get(key)
                .map(|own| match own.as_numbers().as_deref() {
                    Some([_, x]) => (*x, 0.0),
                    Some([_, _, x, y]) => (*x, *y),
                    _ => (own.as_number().unwrap_or(width.x), 0.0),
                });
            if let Some((x, y)) = own {
                width = Point { x, y };
            }
        }
        Ok(matrix.apply_vector(width.x, width.y))
    }

    /// Runs the procedure that a Type 3 font has for its glyphs.
    fn run_glyph(
        &mut self,
        font: &Dict,
        code: u8,
        name: Option<&Object>,
        matrix: Matrix,
        mode: Mode,
    ) -> Res<Point> {
        let build = match (self.entry(font, "BuildGlyph"), name) {
            (Some(procedure), Some(name)) => Some((procedure, name.clone())),
            _ => None,
        };
        let build = match build {
            Some(build) => build,
            None => {
                let procedure = self.entry(font, "BuildChar").ok_or(INVALID_FONT)?;
                (procedure, Object::int(i64::from(code)))
            }
        };
        let outer = self.copy_state()?;
        let (saved, dicts) = (self.saved.len(), self.dicts.len());
        let height = self.stack.len();
        self.state.ctm = matrix;
        self.state.new_path();
        self.state.line_width = 1.0;
        self.state.dash = Rc::from([]);
        self.glyph_width = None;
        let is_silent = mode != Mode::Show;
        self.is_muted += usize::from(is_silent);
        let result = self
            .push(Object::new(Value::Dict(font.clone())))
            .and_then(|()| self.push(build.1))
            .and_then(|()| self.call(&build.0));
        self.is_muted -= usize::from(is_silent);
        self.state = outer;
        self.saved.truncate(saved);
        self.dicts.truncate(dicts);
        self.stack.truncate(height);
        result?;
        let (x, y) = self.glyph_width.take().unwrap_or((0.0, 0.0));
        Ok(matrix.apply_vector(x, y))
    }

    // ----- Outlines -------------------------------------------------------------------------

    fn glyph_name(&self, name: &Object) -> String {
        name.as_name()
            .map_or(String::new(), |name| self.names.text(name))
    }

    fn type1_glyph(&mut self, font: &Dict, name: &Object) -> Res<Rc<Glyph>> {
        let glyphs = self.entry(font, "CharStrings").ok_or(INVALID_FONT)?;
        let glyphs = glyphs.as_dict().ok_or(INVALID_FONT)?.clone();
        let key = self.key_of(name)?;
        let id = (glyphs.id(), key);
        if let Some((_, glyph)) = self.glyphs.get(&id) {
            return Ok(Rc::clone(glyph));
        }
        let private = self.entry(font, "Private");
        let private = private.as_ref().and_then(Object::as_dict).cloned();
        let private = private.unwrap_or_else(Dict::new);
        let skip = self.number_entry(&private, "lenIV").unwrap_or(4.0);
        let subroutines = self.entry(&private, "Subrs");
        let standard = self.name("StandardEncoding");
        let standard = self.system.name(standard);
        let parts = FontParts {
            subroutines: subroutines.as_ref().and_then(Object::as_array).cloned(),
            glyphs: glyphs.clone(),
            standard: standard.as_ref().and_then(Object::as_array).cloned(),
            skip: (skip >= 0.0).then_some(skip as usize),
        };
        let missing = self.name(".notdef");
        let program = glyphs.get(key).or_else(|| glyphs.name(missing));
        let program = program.and_then(|program| parts.program(&program));
        let outline = program
            .map(|program| outline(&program, &parts))
            .unwrap_or_default();
        self.reserve(outline.path.len())?;
        self.spend(outline.path.len() * 4)?;
        let charge = Charge::new(outline.path.len() * size_of::<Segment>() + 200);
        let (x, y) = outline.width;
        let glyph = Rc::new(Glyph {
            path: outline.path,
            width: Point { x, y },
            text: text_of(&self.glyph_name(name)),
            _charge: charge,
        });
        // The dictionary stays alive with the glyph, so that its address stays its own.
        let owner = Object::new(Value::Dict(glyphs));
        self.glyphs.insert(id, (owner, Rc::clone(&glyph)));
        Ok(glyph)
    }

    fn truetype_glyph(&mut self, font: &Dict, name: &Object) -> Res<Rc<Glyph>> {
        let tables = self.entry(font, "sfnts").ok_or(INVALID_FONT)?;
        let tables = tables.as_array().ok_or(INVALID_FONT)?.clone();
        let directory = self.entry(font, "GlyphDirectory");
        let number = match name.value {
            Value::Name(name) => {
                let glyphs = self.entry(font, "CharStrings").ok_or(INVALID_FONT)?;
                let glyphs = glyphs.as_dict().ok_or(INVALID_FONT)?;
                let missing = self.name(".notdef");
                let number = glyphs.name(name).or_else(|| glyphs.name(missing));
                number.and_then(|number| number.as_int()).unwrap_or(0)
            }
            _ => name.as_int().ok_or(TYPE_CHECK)?,
        };
        let id = (tables.data.id, Key::Int(number));
        if let Some((_, glyph)) = self.glyphs.get(&id) {
            return Ok(Rc::clone(glyph));
        }
        let mut bytes = Vec::new();
        for part in tables.items() {
            let mut part = part.as_bytes().ok_or(TYPE_CHECK)?;
            // Strings of an odd length have one more byte, which is not part of the font.
            if part.len() % 2 == 1 {
                part.pop();
            }
            bytes.extend(part);
        }
        self.spend(bytes.len() / 64)?;
        if let Some(directory) = directory {
            let skip = self.number_entry(font, "MetricsCount").unwrap_or(0.0) as usize * 2;
            let find = |glyph: u16| {
                let data = match &directory.value {
                    Value::Dict(dict) => dict.get(Key::Int(glyph.into())),
                    Value::Array(array) => array.get(glyph.into()),
                    _ => None,
                };
                let data = data?.as_bytes()?;
                Some(data.get(skip..)?.to_vec())
            };
            let first = u16::try_from(number).unwrap_or(0);
            bytes = crate::sfnt::with_glyphs(&bytes, first, &find).unwrap_or(bytes);
        }
        let number = u16::try_from(number).unwrap_or(0);
        let text = text_of(&self.glyph_name(name));
        let glyph = self.sfnt_glyph(&bytes, number, text)?;
        let owner = Object::new(Value::Array(tables));
        self.glyphs.insert(id, (owner, Rc::clone(&glyph)));
        Ok(glyph)
    }

    fn sfnt_glyph(&mut self, bytes: &[u8], number: u16, text: String) -> Res<Rc<Glyph>> {
        let mut width = 0.0;
        let mut path = Vec::new();
        match ttf_parser::Face::parse(bytes, 0) {
            Ok(face) => {
                let glyph = ttf_parser::GlyphId(number);
                let scale = 1000.0 / f64::from(face.units_per_em());
                let mut collector = Collector {
                    path: Vec::new(),
                    scale,
                    last: Point { x: 0.0, y: 0.0 },
                };
                face.outline_glyph(glyph, &mut collector);
                path = collector.path;
                width = f64::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale;
            }
            Err(error) => self.warn(format!("a TrueType font is damaged: {error}")),
        }
        self.reserve(path.len())?;
        let charge = Charge::new(path.len() * size_of::<Segment>() + 200);
        let glyph = Rc::new(Glyph {
            path,
            width: Point { x: width, y: 0.0 },
            text,
            _charge: charge,
        });
        Ok(glyph)
    }

    /// `number hlx@font font`
    pub(crate) fn push_page_font(&mut self) -> Res {
        let number = self.pop_int()?;
        let font = self.new_dict()?;
        let encoding = (0..256).map(Object::int).collect();
        for (name, value) in [
            ("FontType", Object::int(PAGE_FONT as i64)),
            (
                "FontMatrix",
                Object::numbers(&[0.001, 0.0, 0.0, 0.001, 0.0, 0.0]),
            ),
            ("FontBBox", Object::numbers(&[0.0; 4])),
            ("Encoding", Object::array(encoding)),
            ("FontNumber", Object::int(number)),
        ] {
            let name = self.name(name);
            font.put(Key::Name(name), value);
        }
        self.push(Object::new(Value::Dict(font)))
    }

    fn page_glyph(&mut self, font: &Dict, code: &Object) -> Res<Rc<Glyph>> {
        let number = self.number_entry(font, "FontNumber").unwrap_or(0.0) as usize;
        let code = code.as_int().and_then(|code| u8::try_from(code).ok());
        let code = code.unwrap_or(0);
        // No value has such an address, since they count from zero.
        let id = (usize::MAX - number, Key::Int(code.into()));
        if let Some((_, glyph)) = self.glyphs.get(&id) {
            return Ok(Rc::clone(glyph));
        }
        let found = self.font_files.page_glyph(number, code);
        let found = found.ok_or(INVALID_FONT)?;
        let glyph = self.sfnt_glyph(&found.font, found.glyph, found.text)?;
        self.glyphs
            .insert(id, (Object::new(Value::Null), Rc::clone(&glyph)));
        Ok(glyph)
    }

    /// The font called `name` in `resources`, or an error that programs test for.
    pub(crate) fn known_font(&mut self, name: Atom) -> bool {
        self.fonts.name(name).is_some() || {
            let text = self.names.text(name);
            let (_, is_close) = standard_file(&text);
            is_close
                && FAMILIES.iter().any(|(words, _)| {
                    words
                        .iter()
                        .any(|word| text.to_ascii_lowercase().starts_with(word))
                })
        }
    }
}
