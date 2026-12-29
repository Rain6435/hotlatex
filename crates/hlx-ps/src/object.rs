//! Values of the PostScript language.

use std::collections::HashMap;
use std::rc::Rc;

use crate::budget::{Charge, Held, work};
use crate::graphics::{GState, Space};
use crate::stream::File;

/// Bytes of an entry in a dictionary.
const ENTRY: usize = 80;

/// Number of an interned name.
pub(crate) type Atom = u32;

/// Why execution leaves the current operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Signal {
    /// A PostScript error, by its name.
    Error(&'static str),
    Stop,
    Exit,
    /// The page is complete.
    Quit,
    /// A limit of this interpreter, which `stopped` does not catch.
    Limit,
}

pub(crate) type Res<T = ()> = Result<T, Signal>;

pub(crate) const TYPE_CHECK: Signal = Signal::Error("typecheck");
pub(crate) const RANGE_CHECK: Signal = Signal::Error("rangecheck");
pub(crate) const UNDEFINED: Signal = Signal::Error("undefined");

#[derive(Clone)]
pub(crate) struct Object {
    pub(crate) value: Value,
    pub(crate) exec: bool,
}

#[derive(Clone)]
pub(crate) enum Value {
    Null,
    Mark,
    Int(i64),
    Real(f64),
    Bool(bool),
    Name(Atom),
    Op(usize),
    Str(Text),
    Array(Array),
    Dict(Dict),
    File(File),
    /// Depth of the graphics stack at `save`.
    Save(usize),
    GState(Rc<GState>),
}

/// Part of a string that others may share.
#[derive(Clone)]
pub(crate) struct Text {
    pub(crate) data: Rc<Held<Vec<u8>>>,
    pub(crate) start: usize,
    pub(crate) len: usize,
}

/// Part of an array that others may share.
#[derive(Clone)]
pub(crate) struct Array {
    pub(crate) data: Rc<Held<Vec<Object>>>,
    pub(crate) start: usize,
    pub(crate) len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Key {
    Name(Atom),
    Int(i64),
    Real(u64),
    Bool(bool),
    /// Number of a composite value.
    Address(usize),
}

#[derive(Clone)]
pub(crate) struct Dict(
    pub(crate) Rc<Held<HashMap<Key, Object>>>,
    /// Whether it is in global memory, which `restore` leaves alone.
    pub(crate) bool,
);

impl Object {
    pub(crate) const fn new(value: Value) -> Self {
        Self { value, exec: false }
    }

    pub(crate) const fn executable(value: Value) -> Self {
        Self { value, exec: true }
    }

    pub(crate) fn number(value: f64) -> Self {
        // PostScript has real numbers of this size only, which programs can tell.
        Self::new(Value::Real(f64::from(value as f32)))
    }

    /// An integer, or a real number if it does not fit.
    pub(crate) fn int(value: i64) -> Self {
        if i32::try_from(value).is_ok() {
            Self::new(Value::Int(value))
        } else {
            Self::number(value as f64)
        }
    }

    pub(crate) fn text(bytes: Vec<u8>) -> Self {
        Self::new(Value::Str(Text::new(bytes)))
    }

    pub(crate) fn array(items: Vec<Self>) -> Self {
        Self::new(Value::Array(Array::new(items)))
    }

    pub(crate) fn numbers(items: &[f64]) -> Self {
        Self::array(items.iter().copied().map(Self::number).collect())
    }

    pub(crate) const fn as_number(&self) -> Option<f64> {
        match self.value {
            Value::Int(value) => Some(value as f64),
            Value::Real(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) const fn as_int(&self) -> Option<i64> {
        match self.value {
            Value::Int(value) => Some(value),
            Value::Real(value) if value == value.trunc() => Some(value as i64),
            _ => None,
        }
    }

    pub(crate) const fn as_name(&self) -> Option<Atom> {
        match self.value {
            Value::Name(name) => Some(name),
            _ => None,
        }
    }

    pub(crate) const fn as_dict(&self) -> Option<&Dict> {
        match &self.value {
            Value::Dict(dict) => Some(dict),
            _ => None,
        }
    }

    pub(crate) const fn as_array(&self) -> Option<&Array> {
        match &self.value {
            Value::Array(array) => Some(array),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<Vec<u8>> {
        match &self.value {
            Value::Str(text) => Some(text.bytes()),
            _ => None,
        }
    }

    /// The numbers of an array.
    pub(crate) fn as_numbers(&self) -> Option<Vec<f64>> {
        let items = self.as_array()?.items();
        items.iter().map(Self::as_number).collect()
    }

    pub(crate) const fn is_procedure(&self) -> bool {
        matches!(self.value, Value::Array(_)) && self.exec
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (&self.value, &other.value) {
            (Value::Str(a), Value::Str(b)) => a.len == b.len && a.bytes() == b.bytes(),
            (Value::Null, Value::Null) | (Value::Mark, Value::Mark) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Name(a), Value::Name(b)) => a == b,
            (Value::Op(a), Value::Op(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => {
                Rc::ptr_eq(&a.data, &b.data) && a.start == b.start && a.len == b.len
            }
            (Value::Dict(a), Value::Dict(b)) => Rc::ptr_eq(&a.0, &b.0),
            (Value::File(a), Value::File(b)) => a.is_same(b),
            _ => match (self.as_number(), other.as_number()) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            },
        }
    }
}

impl Text {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        Self {
            data: Rc::new(Held::new(bytes, len)),
            start: 0,
            len,
        }
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        work(self.len / 16);
        let data = self.data.borrow();
        data.get(self.start..self.start + self.len)
            .unwrap_or_default()
            .to_vec()
    }

    pub(crate) fn part(&self, start: usize, len: usize) -> Res<Self> {
        match start.checked_add(len) {
            Some(end) if end <= self.len => Ok(Self {
                data: Rc::clone(&self.data),
                start: self.start + start,
                len,
            }),
            _ => Err(RANGE_CHECK),
        }
    }

    pub(crate) fn put(&self, at: usize, bytes: &[u8]) -> Res {
        self.part(at, bytes.len())?;
        let start = self.start + at;
        let mut data = self.data.borrow_mut();
        let target = data.get_mut(start..start + bytes.len());
        target.ok_or(RANGE_CHECK)?.copy_from_slice(bytes);
        Ok(())
    }
}

impl Array {
    pub(crate) fn new(items: Vec<Object>) -> Self {
        let len = items.len();
        Self {
            data: Rc::new(Held::new(items, len * size_of::<Object>())),
            start: 0,
            len,
        }
    }

    pub(crate) fn items(&self) -> Vec<Object> {
        work(self.len / 8);
        let data = self.data.borrow();
        data.get(self.start..self.start + self.len)
            .unwrap_or_default()
            .to_vec()
    }

    pub(crate) fn get(&self, at: usize) -> Option<Object> {
        if at >= self.len {
            return None;
        }
        self.data.borrow().get(self.start + at).cloned()
    }

    pub(crate) fn part(&self, start: usize, len: usize) -> Res<Self> {
        match start.checked_add(len) {
            Some(end) if end <= self.len => Ok(Self {
                data: Rc::clone(&self.data),
                start: self.start + start,
                len,
            }),
            _ => Err(RANGE_CHECK),
        }
    }

    pub(crate) fn put(&self, at: usize, items: &[Object]) -> Res {
        self.part(at, items.len())?;
        let start = self.start + at;
        let mut data = self.data.borrow_mut();
        let target = data.get_mut(start..start + items.len());
        target.ok_or(RANGE_CHECK)?.clone_from_slice(items);
        Ok(())
    }
}

impl Dict {
    pub(crate) fn new() -> Self {
        Self(Rc::new(Held::new(HashMap::new(), 0)), false)
    }

    pub(crate) fn global() -> Self {
        Self(Rc::new(Held::new(HashMap::new(), 0)), true)
    }

    pub(crate) fn get(&self, key: Key) -> Option<Object> {
        self.0.borrow().get(&key).cloned()
    }

    pub(crate) fn name(&self, name: Atom) -> Option<Object> {
        self.get(Key::Name(name))
    }

    /// Returns the value that was there before.
    pub(crate) fn put(&self, key: Key, value: Object) -> Option<Object> {
        let before = self.0.borrow_mut().insert(key, value);
        if before.is_none() {
            self.0.charge.add(ENTRY);
        }
        before
    }

    pub(crate) fn remove(&self, key: Key) -> Option<Object> {
        self.0.borrow_mut().remove(&key)
    }

    pub(crate) fn len(&self) -> usize {
        self.0.borrow().len()
    }

    /// Entries in an order that is the same in every run.
    pub(crate) fn entries(&self) -> Vec<(Key, Object)> {
        let dict = self.0.borrow();
        work(dict.len());
        let mut entries: Vec<_> = dict.iter().map(|(k, v)| (*k, v.clone())).collect();
        entries.sort_by_key(|(key, _)| *key);
        entries
    }

    pub(crate) fn copy(&self) -> Self {
        let entries = self.0.borrow().clone();
        work(entries.len());
        let size = entries.len() * ENTRY;
        Self(Rc::new(Held::new(entries, size)), self.1)
    }

    pub(crate) fn id(&self) -> usize {
        self.0.id
    }
}

/// Names and their numbers.
#[derive(Default)]
pub(crate) struct Names {
    names: Vec<Rc<[u8]>>,
    numbers: HashMap<Rc<[u8]>, Atom>,
    charge: Charge,
}

impl Names {
    pub(crate) fn intern(&mut self, name: &[u8]) -> Atom {
        if let Some(number) = self.numbers.get(name) {
            return *number;
        }
        let number = self.names.len() as Atom;
        self.charge.add(name.len() + 100);
        let name: Rc<[u8]> = Rc::from(name);
        self.names.push(Rc::clone(&name));
        self.numbers.insert(name, number);
        number
    }

    pub(crate) fn get(&self, name: Atom) -> Rc<[u8]> {
        self.names
            .get(name as usize)
            .map_or_else(|| Rc::from(&b""[..]), Rc::clone)
    }

    pub(crate) fn text(&self, name: Atom) -> String {
        String::from_utf8_lossy(&self.get(name)).into_owned()
    }
}

/// Drops values that own each other without recursion, however deep they are nested.
fn dismantle(first: Vec<Object>) {
    let mut waiting = vec![first];
    while let Some(objects) = waiting.pop() {
        for object in objects {
            match object.value {
                Value::Array(array) if Rc::strong_count(&array.data) == 1 => {
                    waiting.push(std::mem::take(&mut *array.data.borrow_mut()));
                }
                Value::Dict(dict) if Rc::strong_count(&dict.0) == 1 => {
                    let entries = std::mem::take(&mut *dict.0.borrow_mut());
                    waiting.push(entries.into_values().collect());
                }
                Value::GState(state) => {
                    if let Ok(mut state) = Rc::try_unwrap(state) {
                        let dicts = [state.font.take(), state.pattern.take()];
                        let dicts = dicts.into_iter().flatten().map(Value::Dict);
                        let mut objects: Vec<Object> = dicts.map(Object::new).collect();
                        let null = Object::new(Value::Null);
                        objects.push(std::mem::replace(&mut state.space_object, null));
                        let space = std::mem::replace(&mut state.space, Space::Gray);
                        space.into_objects(&mut objects);
                        waiting.push(objects);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Drop for Array {
    fn drop(&mut self) {
        if Rc::strong_count(&self.data) == 1
            && let Ok(mut items) = self.data.try_borrow_mut()
            && !items.is_empty()
        {
            let items = std::mem::take(&mut *items);
            dismantle(items);
        }
    }
}

impl Drop for Dict {
    fn drop(&mut self) {
        if Rc::strong_count(&self.0) == 1
            && let Ok(mut entries) = self.0.try_borrow_mut()
            && !entries.is_empty()
        {
            let entries = std::mem::take(&mut *entries);
            dismantle(entries.into_values().collect());
        }
    }
}
