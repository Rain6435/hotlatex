//! Runs programs: the stacks, control flow and errors.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use crate::FontSource;
use crate::budget::{Charge, Held, room, work, worked};
use crate::graphics::{GState, Segment};
use crate::object::{
    Array, Atom, Dict, Key, Names, Object, RANGE_CHECK, Res, Signal, TYPE_CHECK, UNDEFINED, Value,
};
use crate::operators::{OPERATORS, Operator};
use crate::output::{Glyph, Output};
use crate::page::Record;
use crate::scan::scan;
use crate::stream::File;

/// Operators and objects that a figure may run. Large ones need some ten million.
const MAX_STEPS: u64 = if cfg!(test) { 2_000_000 } else { 150_000_000 };
/// Segments of one path.
const MAX_PATH: usize = if cfg!(test) { 200_000 } else { 4_000_000 };
const MAX_STACK: usize = 400_000;
const MAX_FRAMES: usize = 20_000;
/// Operators inside of operators, such as a procedure for `image` that shows an image.
const MAX_CALLS: usize = 24;

/// What is being run.
pub(crate) enum Frame {
    Procedure {
        array: Array,
        at: usize,
    },
    File(File),
    Repeat {
        left: i64,
        body: Object,
    },
    Loop(Object),
    For {
        next: f64,
        step: f64,
        limit: f64,
        is_int: bool,
        body: Object,
    },
    /// The values for each turn, the last one first.
    Each {
        values: Vec<Object>,
        per_turn: usize,
        body: Object,
        _charge: Charge,
    },
    Stopped,
}

/// What `save` notes besides the graphics state.
#[derive(Clone, Copy)]
pub(crate) struct Save {
    undo: usize,
    is_global: bool,
    /// Whether another one is open.
    is_logging: bool,
}

/// What was there before a change.
enum Undo {
    Entry(Dict, Key, Option<Object>),
    Items(Array, usize, Vec<Object>),
}

pub(crate) struct Interpreter<'a> {
    pub(crate) names: Names,
    pub(crate) stack: Vec<Object>,
    /// What the current operator took from the stack, to put it back after an error.
    taken: Vec<Object>,
    pub(crate) dicts: Vec<Dict>,
    pub(crate) frames: Vec<Frame>,
    calls: usize,
    steps: u64,
    pub(crate) system: Dict,
    pub(crate) fonts: Dict,
    pub(crate) error_info: Dict,
    /// What the program itself does after an error.
    errors: Dict,
    /// Resources by category and name.
    pub(crate) resources: HashMap<Atom, Dict>,
    /// Dictionaries that may refer to themselves, to empty them at the end.
    made_dicts: Vec<std::rc::Weak<Held<HashMap<Key, Object>>>>,
    /// Arrays that hold other values because of `put`, for the same reason.
    changed_arrays: Vec<std::rc::Weak<Held<Vec<Object>>>>,
    pub(crate) state: GState,
    pub(crate) saved: Vec<(GState, Option<Save>)>,
    /// How to undo the changes since the first `save` that is still open.
    undo: Vec<Undo>,
    undo_charge: Charge,
    is_logging: bool,
    pub(crate) is_global: bool,
    pub(crate) output: Output,
    /// Above zero while only the width of glyphs matters.
    pub(crate) is_muted: usize,
    /// Width that a procedure of a Type 3 font has set.
    pub(crate) glyph_width: Option<(f64, f64)>,
    pub(crate) glyphs: HashMap<(usize, Key), (Object, Rc<Glyph>)>,
    pub(crate) font_files: &'a dyn FontSource,
    pub(crate) random: i64,
    pub(crate) area: [f64; 4],
    /// What a page has so far, unless this is a figure.
    pub(crate) page: Option<Record>,
    warnings: BTreeSet<String>,
}

impl<'a> Interpreter<'a> {
    pub(crate) fn new(font_files: &'a dyn FontSource, area: [f64; 4]) -> Self {
        let mut names = Names::default();
        let gray = Object::array(vec![Object::new(Value::Name(names.intern(b"DeviceGray")))]);
        let mut interpreter = Self {
            names,
            stack: Vec::new(),
            taken: Vec::new(),
            dicts: Vec::new(),
            frames: Vec::new(),
            calls: 0,
            steps: 0,
            system: Dict::new(),
            fonts: Dict::new(),
            error_info: Dict::new(),
            errors: Dict::new(),
            resources: HashMap::new(),
            made_dicts: Vec::new(),
            changed_arrays: Vec::new(),
            state: GState::new(gray),
            saved: Vec::new(),
            undo: Vec::new(),
            undo_charge: Charge::default(),
            is_logging: false,
            is_global: false,
            output: Output::new(),
            is_muted: 0,
            glyph_width: None,
            glyphs: HashMap::new(),
            font_files,
            random: 1,
            area,
            page: None,
            warnings: BTreeSet::new(),
        };
        interpreter.define_system();
        interpreter
    }

    fn define_system(&mut self) {
        let system = self.system.clone();
        for (index, (name, _)) in OPERATORS.iter().enumerate() {
            let name = self.names.intern(name.as_bytes());
            let operator = Object::executable(Value::Op(index));
            system.put(Key::Name(name), operator);
        }
        // Programs replace these, or call them from their own.
        const ERRORS: &str = "configurationerror dictfull dictstackoverflow dictstackunderflow \
            execstackoverflow handleerror interrupt invalidaccess invalidexit invalidfileaccess \
            invalidfont invalidrestore ioerror limitcheck nocurrentpoint rangecheck \
            stackoverflow stackunderflow syntaxerror timeout typecheck undefined \
            undefinedfilename undefinedresource undefinedresult unmatchedmark unregistered VMerror";
        for name in ERRORS.split_ascii_whitespace() {
            let handler = match name {
                "handleerror" => "hlx@handle",
                _ => "hlx@error",
            };
            let (name, handler) = (self.name(name), self.name(handler));
            if let Some(handler) = system.name(handler) {
                self.errors.put(Key::Name(name), handler);
            }
        }
        let mut define = |name: &str, value: Object| {
            let name = self.names.intern(name.as_bytes());
            system.put(Key::Name(name), value);
        };
        let dict = |dict: &Dict| Object::new(Value::Dict(dict.clone()));
        let [user, status] = std::array::from_fn(|_| Dict::new());
        let global = Dict::global();
        let error = self.errors.clone();
        define("systemdict", dict(&system));
        define("userdict", dict(&user));
        define("globaldict", dict(&global));
        define("statusdict", dict(&status));
        define("errordict", dict(&error));
        define("$error", dict(&self.error_info.clone()));
        define("FontDirectory", dict(&self.fonts.clone()));
        define("SharedFontDirectory", dict(&self.fonts.clone()));
        define("GlobalFontDirectory", dict(&self.fonts.clone()));
        define("true", Object::new(Value::Bool(true)));
        define("false", Object::new(Value::Bool(false)));
        define("null", Object::new(Value::Null));
        define("languagelevel", Object::int(3));
        define("version", Object::text(b"3010".to_vec()));
        // Packages ask for this one to leave out what works around Distiller.
        define("product", Object::text(b"GPL Ghostscript".to_vec()));
        define("revision", Object::int(10_000));
        define("serialnumber", Object::int(0));
        // Photoshop writes gray pictures for printers without colour.
        let inks = Key::Name(self.names.intern(b"processcolors"));
        let mut four = Object::array(vec![Object::int(4)]);
        four.exec = true;
        status.put(inks, four);
        let standard = crate::font::standard_encoding(&mut self.names);
        let latin = crate::font::latin1_encoding(&mut self.names);
        for (name, encoding) in [("StandardEncoding", standard), ("ISOLatin1Encoding", latin)] {
            let name = self.names.intern(name.as_bytes());
            let encoding = Object::array(encoding);
            system.put(Key::Name(name), encoding.clone());
            let category = self.names.intern(b"Encoding");
            let table = self.resources.entry(category).or_insert_with(Dict::new);
            table.put(Key::Name(name), encoding);
        }
        for made in [&system, &user, &global, &status, &error] {
            self.made_dicts.push(Rc::downgrade(&made.0));
        }
        self.dicts = vec![system, global, user];
    }

    pub(crate) fn run_figure(mut self, program: &[u8]) -> (Vec<u8>, Vec<String>) {
        self.run_file(&File::new(program.to_vec()));
        let output = std::mem::replace(&mut self.output, Output::new());
        let pdf = output.finish(self.area);
        (pdf, self.clean_up())
    }

    /// Runs a program. Returns whether it stopped because of an error, with a warning about that.
    pub(crate) fn run_file(&mut self, file: &File) -> bool {
        let what = if self.page.is_some() {
            "PostScript of the page"
        } else {
            "figure"
        };
        self.frames.push(Frame::File(file.clone()));
        match self.run(0) {
            Ok(()) | Err(Signal::Quit) => return false,
            Err(Signal::Limit) => {
                self.warn(format!(
                    "the {what} is too complex; the rest of it is missing"
                ));
                if let Some(record) = &mut self.page {
                    record.is_cut = true;
                }
                return false;
            }
            Err(Signal::Error(name)) => {
                let command = self.names.intern(b"command");
                let command = self.error_info.name(command);
                let mut command = command.map_or(String::new(), |object| self.describe(&object));
                if let Some(Value::Name(name)) = self.stack.last().map(|object| &object.value) {
                    command = format!("/{} {command}", self.names.text(*name));
                }
                let missing = if self.page.is_some() {
                    "part of the page"
                } else {
                    "the rest of the figure"
                };
                self.warn(format!(
                    "PostScript error {name} in `{command}`; {missing} is missing"
                ));
            }
            Err(Signal::Stop | Signal::Exit) => {
                self.warn("the program stopped early".to_owned());
            }
        }
        true
    }

    /// Lets go of all values and returns the warnings.
    pub(crate) fn clean_up(&mut self) -> Vec<String> {
        for dict in std::mem::take(&mut self.made_dicts) {
            if let Some(dict) = dict.upgrade() {
                // The entries may own the last reference to other dictionaries.
                let entries = std::mem::take(&mut *dict.borrow_mut());
                drop(entries);
            }
        }
        for array in std::mem::take(&mut self.changed_arrays) {
            if let Some(array) = array.upgrade() {
                let items = std::mem::take(&mut *array.borrow_mut());
                drop(items);
            }
        }
        std::mem::take(&mut self.warnings).into_iter().collect()
    }

    pub(crate) fn warn(&mut self, mut warning: String) {
        if let Some((end, _)) = warning.char_indices().nth(300) {
            warning.truncate(end);
        }
        if self.warnings.len() < 50 {
            self.warnings.insert(warning);
        }
    }

    fn describe(&self, object: &Object) -> String {
        match &object.value {
            Value::Name(name) => self.names.text(*name),
            Value::Op(index) => OPERATORS
                .get(*index)
                .map_or("", |(name, _)| name)
                .to_owned(),
            _ => String::new(),
        }
    }

    // ----- Limits ---------------------------------------------------------------------------

    /// Counts work that one operator does on many values.
    pub(crate) fn spend(&mut self, steps: usize) -> Res {
        self.steps += steps as u64;
        if self.steps + worked() > MAX_STEPS || room() == 0 || self.state.path.len() > MAX_PATH {
            return Err(Signal::Limit);
        }
        Ok(())
    }

    /// Counts the work for new values, and fails if there is no memory for a byte of each. What
    /// they really take counts as long as they exist.
    pub(crate) fn reserve(&mut self, values: usize) -> Res {
        self.check_room(values)?;
        self.spend(values / 16)
    }

    /// Fails unless there is memory for `bytes` more.
    pub(crate) fn check_room(&self, bytes: usize) -> Res {
        if bytes >= room() {
            return Err(Signal::Limit);
        }
        Ok(())
    }

    /// A copy of the graphics state, to come back to.
    pub(crate) fn copy_state(&mut self) -> Res<GState> {
        self.reserve(self.state.path.len() + self.state.clips.len() + 1)?;
        self.check_room(self.state.path.len() * size_of::<Segment>())?;
        Ok(self.state.copy())
    }

    pub(crate) fn new_dict(&mut self) -> Res<Dict> {
        self.reserve(8)?;
        let dict = if self.is_global {
            Dict::global()
        } else {
            Dict::new()
        };
        if self.made_dicts.len() == self.made_dicts.capacity() {
            self.made_dicts.retain(|dict| dict.strong_count() > 0);
        }
        self.made_dicts.push(Rc::downgrade(&dict.0));
        Ok(dict)
    }

    // ----- Saved memory ---------------------------------------------------------------------

    /// Sets an entry, or removes it, so that `restore` can undo that.
    pub(crate) fn define(&mut self, dict: &Dict, key: Key, value: Option<Object>) -> Res {
        self.reserve(1)?;
        let before = match value {
            Some(value) => dict.put(key, value),
            None => dict.remove(key),
        };
        if self.is_logging && !dict.1 {
            self.push_undo(Undo::Entry(dict.clone(), key, before), 1);
        }
        Ok(())
    }

    pub(crate) fn set_item(&mut self, array: &Array, at: usize, value: Object) -> Res {
        self.set_items(array, at, &[value])
    }

    /// Puts `items` into an array, so that `restore` can undo that.
    pub(crate) fn set_items(&mut self, array: &Array, at: usize, items: &[Object]) -> Res {
        work(items.len() / 8);
        let part = array.part(at, items.len())?;
        // Programs that fill a global array still have global memory on.
        if self.is_logging && !self.is_global {
            let before = part.items();
            self.push_undo(Undo::Items(part.clone(), 0, before), items.len());
        }
        part.put(0, items)?;
        let owns = |object: &Object| {
            matches!(
                object.value,
                Value::Array(_) | Value::Dict(_) | Value::GState(_)
            )
        };
        if items.iter().any(owns) {
            if self.changed_arrays.len() == self.changed_arrays.capacity() {
                self.changed_arrays.retain(|array| array.strong_count() > 0);
            }
            self.changed_arrays.push(Rc::downgrade(&array.data));
        }
        Ok(())
    }

    fn push_undo(&mut self, undo: Undo, items: usize) {
        self.undo_charge
            .add(size_of::<Undo>() + items * size_of::<Object>());
        self.undo.push(undo);
    }

    /// Lets changes stay, for a font file that is read inside of a `save`.
    pub(crate) fn stop_logging(&mut self) -> (bool, bool) {
        let logging = (self.is_logging, self.is_global);
        (self.is_logging, self.is_global) = (false, true);
        logging
    }

    pub(crate) fn start_logging(&mut self, logging: (bool, bool)) {
        (self.is_logging, self.is_global) = logging;
    }

    /// Whether what is drawn now goes to the page.
    pub(crate) fn can_draw(&self) -> bool {
        let is_clipped = self.state.clip.as_ref().is_some_and(|clip| clip.is_empty);
        self.is_muted == 0 && !self.state.has_no_device && !is_clipped
    }

    pub(crate) fn save(&mut self) -> Save {
        Save {
            undo: self.undo.len(),
            is_global: self.is_global,
            is_logging: std::mem::replace(&mut self.is_logging, true),
        }
    }

    /// Takes back what changed since `save`.
    pub(crate) fn restore(&mut self, save: Save) -> Res {
        self.is_global = save.is_global;
        while self.undo.len() > save.undo {
            match self.undo.pop() {
                Some(Undo::Entry(dict, key, Some(value))) => drop(dict.put(key, value)),
                Some(Undo::Entry(dict, key, None)) => drop(dict.remove(key)),
                Some(Undo::Items(array, at, items)) => array.put(at, &items)?,
                None => break,
            }
        }
        // Arrays are too rare here to count each one again.
        self.undo_charge.set(self.undo.len() * size_of::<Undo>());
        self.is_logging = save.is_logging;
        Ok(())
    }

    // ----- Stack ----------------------------------------------------------------------------

    pub(crate) fn push(&mut self, object: Object) -> Res {
        if self.stack.len() >= MAX_STACK {
            return Err(Signal::Error("stackoverflow"));
        }
        self.stack.push(object);
        Ok(())
    }

    pub(crate) fn push_number(&mut self, value: f64) -> Res {
        if !(value as f32).is_finite() {
            return Err(Signal::Error("undefinedresult"));
        }
        self.push(Object::number(value))
    }

    pub(crate) fn push_int(&mut self, value: i64) -> Res {
        self.push(Object::int(value))
    }

    pub(crate) fn push_bool(&mut self, value: bool) -> Res {
        self.push(Object::new(Value::Bool(value)))
    }

    pub(crate) fn pop(&mut self) -> Res<Object> {
        let object = self.stack.pop().ok_or(Signal::Error("stackunderflow"))?;
        self.taken.push(object.clone());
        Ok(object)
    }

    pub(crate) fn pop_number(&mut self) -> Res<f64> {
        self.pop()?.as_number().ok_or(TYPE_CHECK)
    }

    /// Takes `N` numbers, in the order in which they were pushed.
    pub(crate) fn pop_numbers<const N: usize>(&mut self) -> Res<[f64; N]> {
        let mut numbers = [0.0; N];
        for number in numbers.iter_mut().rev() {
            *number = self.pop_number()?;
        }
        Ok(numbers)
    }

    pub(crate) fn pop_int(&mut self) -> Res<i64> {
        self.pop()?.as_int().ok_or(TYPE_CHECK)
    }

    pub(crate) fn pop_size(&mut self) -> Res<usize> {
        usize::try_from(self.pop_int()?).map_err(|_| RANGE_CHECK)
    }

    pub(crate) fn pop_bool(&mut self) -> Res<bool> {
        match self.pop()?.value {
            Value::Bool(value) => Ok(value),
            _ => Err(TYPE_CHECK),
        }
    }

    pub(crate) fn pop_dict(&mut self) -> Res<Dict> {
        match self.pop()?.value {
            Value::Dict(dict) => Ok(dict),
            _ => Err(TYPE_CHECK),
        }
    }

    pub(crate) fn pop_array(&mut self) -> Res<Array> {
        match self.pop()?.value {
            Value::Array(array) => Ok(array),
            _ => Err(TYPE_CHECK),
        }
    }

    pub(crate) fn pop_file(&mut self) -> Res<File> {
        match self.pop()?.value {
            Value::File(file) => Ok(file),
            _ => Err(TYPE_CHECK),
        }
    }

    pub(crate) fn pop_procedure(&mut self) -> Res<Object> {
        let object = self.pop()?;
        if object.is_procedure() {
            Ok(object)
        } else {
            Err(TYPE_CHECK)
        }
    }

    pub(crate) fn pop_bytes(&mut self) -> Res<Vec<u8>> {
        self.pop()?.as_bytes().ok_or(TYPE_CHECK)
    }

    /// Takes everything above the last mark, and the mark.
    pub(crate) fn pop_to_mark(&mut self) -> Res<Vec<Object>> {
        let mark = self
            .stack
            .iter()
            .rposition(|object| matches!(object.value, Value::Mark));
        let mark = mark.ok_or(Signal::Error("unmatchedmark"))?;
        work((self.stack.len() - mark) / 16);
        let objects = self.stack.split_off(mark + 1);
        self.stack.pop();
        Ok(objects)
    }

    // ----- Names ----------------------------------------------------------------------------

    pub(crate) fn name(&mut self, name: &str) -> Atom {
        self.names.intern(name.as_bytes())
    }

    /// The value of `name` in `dict`.
    pub(crate) fn entry(&mut self, dict: &Dict, name: &str) -> Option<Object> {
        let name = self.name(name);
        dict.name(name)
    }

    pub(crate) fn number_entry(&mut self, dict: &Dict, name: &str) -> Option<f64> {
        self.entry(dict, name)?.as_number()
    }

    pub(crate) fn lookup(&self, name: Atom) -> Option<Object> {
        // Most figures have a few dictionaries, for which one step is enough.
        if self.dicts.len() > 32 {
            work(self.dicts.len() / 16);
        }
        self.dicts.iter().rev().find_map(|dict| dict.name(name))
    }

    pub(crate) fn key_of(&mut self, object: &Object) -> Res<Key> {
        Ok(match &object.value {
            Value::Name(name) => Key::Name(*name),
            Value::Str(text) => Key::Name(self.names.intern(&text.bytes())),
            Value::Bool(value) => Key::Bool(*value),
            Value::Int(value) => Key::Int(*value),
            Value::Real(value) => match object.as_int() {
                Some(value) => Key::Int(value),
                None => Key::Real(value.to_bits()),
            },
            Value::Dict(dict) => Key::Address(dict.id()),
            Value::Array(array) => Key::Address(array.data.id),
            Value::Op(index) => Key::Address(*index),
            Value::Null => return Err(TYPE_CHECK),
            _ => return Err(TYPE_CHECK),
        })
    }

    pub(crate) fn object_of(&self, key: Key) -> Object {
        Object::new(match key {
            Key::Name(name) => Value::Name(name),
            Key::Int(value) => Value::Int(value),
            Key::Real(bits) => Value::Real(f64::from_bits(bits)),
            Key::Bool(value) => Value::Bool(value),
            Key::Address(_) => Value::Null,
        })
    }

    // ----- Execution ------------------------------------------------------------------------

    pub(crate) fn push_frame(&mut self, frame: Frame) -> Res {
        if self.frames.len() >= MAX_FRAMES {
            return Err(Signal::Error("execstackoverflow"));
        }
        self.frames.push(frame);
        Ok(())
    }

    /// Runs `object` to its end from inside an operator.
    pub(crate) fn call(&mut self, object: &Object) -> Res {
        if self.calls >= MAX_CALLS {
            return Err(Signal::Error("limitcheck"));
        }
        let base = self.frames.len();
        self.calls += 1;
        let result = self.execute(object.clone()).and_then(|()| self.run(base));
        self.calls -= 1;
        self.frames.truncate(base);
        // The operands of the outer operator are gone by now.
        self.taken.clear();
        result
    }

    /// Runs until only `base` frames are left.
    fn run(&mut self, base: usize) -> Res {
        while self.frames.len() > base {
            if let Err(signal) = self.step() {
                match self.handle(&signal) {
                    Ok(true) => {}
                    Ok(false) => self.unwind(signal, base)?,
                    // The handler does not even begin.
                    Err(signal) => self.unwind(signal, base)?,
                }
            }
        }
        Ok(())
    }

    /// Runs the procedure that the program itself has for an error, if there is one.
    fn handle(&mut self, signal: &Signal) -> Res<bool> {
        let Signal::Error(name) = signal else {
            return Ok(false);
        };
        let name = self.name(name);
        let Some(handler) = self.errors.name(name) else {
            return Ok(false);
        };
        let command = self.name("command");
        let command = self.error_info.name(command);
        // A program without an end of errors must not use all memory.
        if !handler.is_procedure() || self.stack.len() >= MAX_STACK {
            return Ok(false);
        }
        self.stack.extend(command);
        self.execute(handler)?;
        Ok(true)
    }

    fn unwind(&mut self, signal: Signal, base: usize) -> Res {
        match signal {
            Signal::Quit | Signal::Limit => return Err(signal),
            Signal::Exit => {
                while self.frames.len() > base {
                    match self.frames.pop() {
                        Some(
                            Frame::Repeat { .. }
                            | Frame::Loop(_)
                            | Frame::For { .. }
                            | Frame::Each { .. },
                        ) => return Ok(()),
                        // Strings that run are files too, but only the figure itself is one here.
                        Some(frame @ Frame::File(_)) if self.frames.is_empty() => {
                            self.frames.push(frame);
                            return self.unwind(Signal::Error("invalidexit"), base);
                        }
                        Some(frame @ Frame::Stopped) => {
                            self.frames.push(frame);
                            return self.unwind(Signal::Error("invalidexit"), base);
                        }
                        _ => {}
                    }
                }
                return Err(signal);
            }
            Signal::Error(name) => {
                let keys = ["newerror", "errorname"].map(|key| self.name(key));
                let name = self.name(name);
                let info = self.error_info.clone();
                info.put(Key::Name(keys[0]), Object::new(Value::Bool(true)));
                info.put(Key::Name(keys[1]), Object::new(Value::Name(name)));
            }
            Signal::Stop => {}
        }
        while self.frames.len() > base {
            if let Some(Frame::Stopped) = self.frames.pop() {
                return self.push_bool(true);
            }
        }
        Err(signal)
    }

    fn step(&mut self) -> Res {
        self.spend(1)?;
        let Some(frame) = self.frames.last_mut() else {
            return Ok(());
        };
        match frame {
            Frame::Procedure { array, at } => {
                let object = array.get(*at);
                *at += 1;
                // The last call replaces the procedure, so that loops by recursion can go on.
                if *at >= array.len {
                    self.frames.pop();
                }
                match object {
                    Some(object) => self.execute_part(object),
                    None => Ok(()),
                }
            }
            Frame::File(file) => {
                let file = file.clone();
                if self.dicts.len() > 32 {
                    work(self.dicts.len() / 16);
                }
                let dicts = &self.dicts;
                let lookup = |name| dicts.iter().rev().find_map(|dict| dict.name(name));
                match scan(&file, &mut self.names, &lookup)? {
                    Some(object) => {
                        if let Value::Array(array) = &object.value {
                            self.reserve(array.len)?;
                        }
                        self.execute_part(object)
                    }
                    None => {
                        // An error may have changed the frames.
                        self.frames.pop();
                        Ok(())
                    }
                }
            }
            Frame::Repeat { left, body } => {
                if *left <= 0 {
                    self.frames.pop();
                    return Ok(());
                }
                *left -= 1;
                let body = body.clone();
                self.execute(body)
            }
            Frame::Loop(body) => {
                let body = body.clone();
                self.execute(body)
            }
            Frame::For {
                next,
                step,
                limit,
                is_int,
                body,
            } => {
                let value = *next;
                if if *step >= 0.0 {
                    value > *limit
                } else {
                    value < *limit
                } {
                    self.frames.pop();
                    return Ok(());
                }
                *next = f64::from((*next + *step) as f32);
                let object = if *is_int {
                    Object::int(value as i64)
                } else {
                    Object::number(value)
                };
                let body = body.clone();
                self.push(object)?;
                self.execute(body)
            }
            Frame::Each {
                values,
                per_turn,
                body,
                ..
            } => {
                if values.is_empty() {
                    self.frames.pop();
                    return Ok(());
                }
                let body = body.clone();
                for _ in 0..*per_turn {
                    self.stack.extend(values.pop());
                }
                self.execute(body)
            }
            Frame::Stopped => {
                self.frames.pop();
                self.push_bool(false)
            }
        }
    }

    /// Runs an object that is part of a program: procedures there are only values.
    fn execute_part(&mut self, object: Object) -> Res {
        if object.is_procedure() {
            return self.push(object);
        }
        self.execute(object)
    }

    pub(crate) fn execute(&mut self, object: Object) -> Res {
        let mut object = object;
        // Names of names.
        for _ in 0..64 {
            if !object.exec {
                return self.push(object);
            }
            match &object.value {
                Value::Name(name) => match self.lookup(*name) {
                    Some(value) => object = value,
                    None => return self.fail(&object, UNDEFINED),
                },
                Value::Op(index) => {
                    let Some((_, operator)) = OPERATORS.get(*index) else {
                        return Err(UNDEFINED);
                    };
                    return self.operate(&object, *operator);
                }
                Value::Array(array) => {
                    let array = array.clone();
                    if array.len == 0 {
                        return Ok(());
                    }
                    return self.push_frame(Frame::Procedure { array, at: 0 });
                }
                Value::File(file) => return self.push_frame(Frame::File(file.clone())),
                Value::Str(text) => {
                    let file = File::new(text.bytes());
                    return self.push_frame(Frame::File(file));
                }
                Value::Null => return Ok(()),
                _ => return self.push(object),
            }
        }
        Err(Signal::Error("limitcheck"))
    }

    fn operate(&mut self, object: &Object, operator: Operator) -> Res {
        self.taken.clear();
        let result = operator(self);
        if let Err(signal @ Signal::Error(_)) = result {
            while let Some(object) = self.taken.pop() {
                self.stack.push(object);
            }
            return self.fail(object, signal);
        }
        result
    }

    /// Notes which command failed.
    fn fail(&mut self, object: &Object, signal: Signal) -> Res {
        let key = self.name("command");
        self.error_info.put(Key::Name(key), object.clone());
        Err(signal)
    }

    /// The innermost file that is being run.
    pub(crate) fn current_file(&self) -> File {
        let files = self.frames.iter().rev();
        let mut files = files.filter_map(|frame| match frame {
            Frame::File(file) => Some(file.clone()),
            _ => None,
        });
        files.next().unwrap_or_else(|| File::new(Vec::new()))
    }
}
