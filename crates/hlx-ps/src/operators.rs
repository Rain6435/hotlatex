//! The operators of the language.

use std::rc::Rc;

use crate::budget::{Charge, work};
use crate::color::{hsb_to_rgb, rgb_to_hsb};
use crate::font::{Mode, Spacing};
use crate::graphics::{
    Clip, Color, GState, Paint, Segment, Space, bounds, flatten, reverse, stroke_path,
};
use crate::interpreter::{Frame, Interpreter};
use crate::matrix::Matrix;
use crate::object::{
    Array, Dict, Key, Object, RANGE_CHECK, Res, Signal, TYPE_CHECK, Text, UNDEFINED, Value,
};
use crate::scan::parse_number;
use crate::stream::{Fax, File, Filter, Predictor};

pub(crate) type Operator = fn(&mut Interpreter<'_>) -> Res;

const UNDEFINED_RESULT: Signal = Signal::Error("undefinedresult");
const INVALID_ACCESS: Signal = Signal::Error("invalidaccess");
const MAX_ITEMS: usize = 65_535 * 16;

/// Operators that only take operands away.
macro_rules! ignore {
    ($count:literal) => {
        |ps| {
            for _ in 0..$count {
                ps.pop()?;
            }
            Ok(())
        }
    };
}

macro_rules! numbers {
    (|$ps:ident, $numbers:pat_param| $value:expr) => {
        |$ps| {
            let $numbers = $ps.pop_numbers()?;
            let value = $value;
            $ps.push_number(value)
        }
    };
}

pub(crate) static OPERATORS: &[(&str, Operator)] = &[
    // Stack.
    ("pop", ignore!(1)),
    ("exch", |ps| {
        let (b, a) = (ps.pop()?, ps.pop()?);
        ps.push(b)?;
        ps.push(a)
    }),
    ("dup", |ps| {
        let top = ps.stack.last().cloned();
        ps.push(top.ok_or(Signal::Error("stackunderflow"))?)
    }),
    ("copy", copy),
    ("index", |ps| {
        let index = ps.pop_size()?;
        let at = ps.stack.len().checked_sub(index.saturating_add(1));
        let object = at.and_then(|at| ps.stack.get(at)).cloned();
        ps.push(object.ok_or(Signal::Error("stackunderflow"))?)
    }),
    ("roll", |ps| {
        let by = ps.pop_int()?;
        let count = ps.pop_size()?;
        let start = ps.stack.len().checked_sub(count);
        let start = start.ok_or(Signal::Error("stackunderflow"))?;
        if count > 0 {
            ps.spend(count / 8)?;
            ps.stack[start..].rotate_right(by.rem_euclid(count as i64) as usize);
        }
        Ok(())
    }),
    ("clear", |ps| {
        ps.stack.clear();
        Ok(())
    }),
    ("count", |ps| ps.push_int(ps.stack.len() as i64)),
    ("mark", push_mark),
    ("[", push_mark),
    ("<<", push_mark),
    ("cleartomark", |ps| ps.pop_to_mark().map(drop)),
    ("counttomark", |ps| {
        let objects = ps.stack.iter().rev();
        let count = objects.take_while(|object| !matches!(object.value, Value::Mark));
        let count = count.count();
        work(count / 16);
        if count == ps.stack.len() {
            return Err(Signal::Error("unmatchedmark"));
        }
        ps.push_int(count as i64)
    }),
    // Arithmetic.
    ("add", |ps| arithmetic(ps, i64::checked_add, |a, b| a + b)),
    ("sub", |ps| arithmetic(ps, i64::checked_sub, |a, b| a - b)),
    ("mul", |ps| arithmetic(ps, i64::checked_mul, |a, b| a * b)),
    (
        "div",
        numbers!(|ps, [a, b]| {
            if b == 0.0 {
                return Err(UNDEFINED_RESULT);
            }
            a / b
        }),
    ),
    ("idiv", |ps| integers(ps, i64::checked_div)),
    ("mod", |ps| integers(ps, i64::checked_rem)),
    ("neg", |ps| unary(ps, |a| -a)),
    ("abs", |ps| unary(ps, f64::abs)),
    ("ceiling", |ps| unary(ps, f64::ceil)),
    ("floor", |ps| unary(ps, f64::floor)),
    ("round", |ps| unary(ps, |a| (a + 0.5).floor())),
    ("truncate", |ps| unary(ps, f64::trunc)),
    (
        "sqrt",
        numbers!(|ps, [a]| if a < 0.0 {
            return Err(RANGE_CHECK);
        } else {
            a.sqrt()
        }),
    ),
    ("sin", numbers!(|ps, [a]| exact(a, f64::sin))),
    ("cos", numbers!(|ps, [a]| exact(a + 90.0, f64::sin))),
    (
        "atan",
        numbers!(|ps, [a, b]| {
            if a == 0.0 && b == 0.0 {
                return Err(UNDEFINED_RESULT);
            }
            a.atan2(b).to_degrees().rem_euclid(360.0)
        }),
    ),
    ("exp", numbers!(|ps, [a, b]| a.powf(b))),
    (
        "ln",
        numbers!(|ps, [a]| if a <= 0.0 {
            return Err(RANGE_CHECK);
        } else {
            a.ln()
        }),
    ),
    (
        "log",
        numbers!(|ps, [a]| if a <= 0.0 {
            return Err(RANGE_CHECK);
        } else {
            a.log10()
        }),
    ),
    ("rand", |ps| {
        ps.random = ps.random * 16807 % 0x7fff_ffff;
        ps.push_int(ps.random)
    }),
    ("srand", |ps| {
        ps.random = ps.pop_int()?.rem_euclid(0x7fff_fffe) + 1;
        Ok(())
    }),
    ("rrand", |ps| ps.push_int(ps.random)),
    // Comparison and bits.
    ("eq", |ps| {
        let (b, a) = (ps.pop()?, ps.pop()?);
        let same = same(ps, &a, &b);
        ps.push_bool(same)
    }),
    ("ne", |ps| {
        let (b, a) = (ps.pop()?, ps.pop()?);
        let same = same(ps, &a, &b);
        ps.push_bool(!same)
    }),
    ("gt", |ps| compare(ps, std::cmp::Ordering::is_gt)),
    ("ge", |ps| compare(ps, std::cmp::Ordering::is_ge)),
    ("lt", |ps| compare(ps, std::cmp::Ordering::is_lt)),
    ("le", |ps| compare(ps, std::cmp::Ordering::is_le)),
    ("and", |ps| logic(ps, |a, b| a & b)),
    ("or", |ps| logic(ps, |a, b| a | b)),
    ("xor", |ps| logic(ps, |a, b| a ^ b)),
    ("not", |ps| match ps.pop()?.value {
        Value::Bool(value) => ps.push_bool(!value),
        Value::Int(value) => ps.push_int(!value),
        _ => Err(TYPE_CHECK),
    }),
    ("bitshift", |ps| {
        let shift = ps.pop_int()?;
        let value = ps.pop_int()? as u32;
        let shifted = match shift {
            0..=31 => value << shift,
            -31..=-1 => value >> -shift,
            _ => 0,
        };
        ps.push_int(i64::from(shifted.cast_signed()))
    }),
    // Control.
    ("exec", |ps| {
        let object = ps.pop()?;
        ps.execute(object)
    }),
    ("if", |ps| {
        let body = ps.pop_procedure()?;
        if ps.pop_bool()? {
            ps.execute(body)
        } else {
            Ok(())
        }
    }),
    ("ifelse", |ps| {
        let (no, yes) = (ps.pop_procedure()?, ps.pop_procedure()?);
        let body = if ps.pop_bool()? { yes } else { no };
        ps.execute(body)
    }),
    ("for", |ps| {
        let body = ps.pop_procedure()?;
        let (limit, step, next) = (ps.pop()?, ps.pop()?, ps.pop()?);
        let is_int = matches!((&next.value, &step.value), (Value::Int(_), Value::Int(_)));
        let number = |object: &Object| object.as_number().ok_or(TYPE_CHECK);
        let frame = Frame::For {
            next: number(&next)?,
            step: number(&step)?,
            limit: number(&limit)?,
            is_int,
            body,
        };
        ps.push_frame(frame)
    }),
    ("repeat", |ps| {
        let body = ps.pop_procedure()?;
        let left = ps.pop_int()?;
        ps.push_frame(Frame::Repeat { left, body })
    }),
    ("loop", |ps| {
        let body = ps.pop_procedure()?;
        ps.push_frame(Frame::Loop(body))
    }),
    ("forall", for_all),
    ("exit", |_| Err(Signal::Exit)),
    ("stop", |_| Err(Signal::Stop)),
    ("stopped", |ps| {
        let object = ps.pop()?;
        ps.push_frame(Frame::Stopped)?;
        ps.execute(object)
    }),
    ("quit", |_| Err(Signal::Quit)),
    ("countexecstack", |ps| ps.push_int(ps.frames.len() as i64)),
    ("execstack", |ps| {
        let array = ps.pop_array()?;
        ps.push(Object::new(Value::Array(array.part(0, 0)?)))
    }),
    ("handleerror", |_| Ok(())),
    // Types.
    ("type", |ps| {
        let name = match ps.pop()?.value {
            Value::Null => "nulltype",
            Value::Mark => "marktype",
            Value::Int(_) => "integertype",
            Value::Real(_) => "realtype",
            Value::Bool(_) => "booleantype",
            Value::Name(_) => "nametype",
            Value::Op(_) => "operatortype",
            Value::Str(_) => "stringtype",
            Value::Array(_) => "arraytype",
            Value::Dict(_) => "dicttype",
            Value::File(_) => "filetype",
            Value::Save(_) => "savetype",
            Value::GState(_) => "gstatetype",
        };
        let name = ps.name(name);
        ps.push(Object::executable(Value::Name(name)))
    }),
    ("cvlit", |ps| {
        let object = ps.pop()?;
        ps.push(Object::new(object.value))
    }),
    ("cvx", |ps| {
        let object = ps.pop()?;
        ps.push(Object::executable(object.value))
    }),
    ("xcheck", |ps| {
        let object = ps.pop()?;
        ps.push_bool(object.exec)
    }),
    ("executeonly", |_| Ok(())),
    ("noaccess", |_| Ok(())),
    ("readonly", |_| Ok(())),
    ("rcheck", |ps| {
        ps.pop()?;
        ps.push_bool(true)
    }),
    ("wcheck", |ps| {
        ps.pop()?;
        ps.push_bool(true)
    }),
    ("gcheck", |ps| {
        let object = ps.pop()?;
        // Other values may be in either place.
        ps.push_bool(object.as_dict().is_none_or(|dict| dict.1))
    }),
    ("cvi", |ps| {
        let value = convert(ps)?.trunc();
        if value.abs() > 2_147_483_648.0 {
            return Err(RANGE_CHECK);
        }
        ps.push(Object::new(Value::Int(value as i64)))
    }),
    ("cvr", |ps| {
        let value = convert(ps)?;
        ps.push_number(value)
    }),
    ("cvn", |ps| {
        let object = ps.pop()?;
        let name = object.as_bytes().ok_or(TYPE_CHECK)?;
        let value = Value::Name(ps.names.intern(&name));
        ps.push(Object {
            value,
            exec: object.exec,
        })
    }),
    ("cvs", |ps| {
        let text = pop_text(ps)?;
        let object = ps.pop()?;
        let bytes = write_object(ps, &object);
        put_text(ps, &text, &bytes)
    }),
    ("cvrs", |ps| {
        let text = pop_text(ps)?;
        let base = ps.pop_int()?;
        let object = ps.pop()?;
        if base == 10 {
            let bytes = write_object(ps, &object);
            return put_text(ps, &text, &bytes);
        }
        if !(2..=36).contains(&base) {
            return Err(RANGE_CHECK);
        }
        let mut value = object.as_number().ok_or(TYPE_CHECK)? as i64 as u32;
        let mut digits = Vec::new();
        loop {
            let digit = (i64::from(value) % base) as u8;
            digits.push(if digit < 10 {
                b'0' + digit
            } else {
                b'A' + digit - 10
            });
            value = (i64::from(value) / base) as u32;
            if value == 0 {
                break;
            }
        }
        digits.reverse();
        put_text(ps, &text, &digits)
    }),
    // Arrays and strings.
    ("array", |ps| {
        let count = ps.pop_size()?;
        if count > MAX_ITEMS {
            return Err(Signal::Error("limitcheck"));
        }
        ps.reserve(count)?;
        ps.check_room(count * size_of::<Object>())?;
        ps.push(Object::array(vec![Object::new(Value::Null); count]))
    }),
    ("]", |ps| {
        let items = ps.pop_to_mark()?;
        ps.reserve(items.len())?;
        ps.push(Object::array(items))
    }),
    ("string", |ps| {
        let count = ps.pop_size()?;
        if count > MAX_ITEMS * 16 {
            return Err(Signal::Error("limitcheck"));
        }
        ps.reserve(count)?;
        ps.check_room(count)?;
        ps.push(Object::text(vec![0; count]))
    }),
    ("length", |ps| {
        let length = match ps.pop()?.value {
            Value::Array(array) => array.len,
            Value::Str(text) => text.len,
            Value::Dict(dict) => dict.len(),
            Value::Name(name) => ps.names.get(name).len(),
            _ => return Err(TYPE_CHECK),
        };
        ps.push_int(length as i64)
    }),
    ("get", |ps| {
        let key = ps.pop()?;
        let object = ps.pop()?;
        let index = || {
            let index = key.as_int().ok_or(TYPE_CHECK)?;
            usize::try_from(index).map_err(|_| RANGE_CHECK)
        };
        let found = match &object.value {
            Value::Array(array) => array.get(index()?).ok_or(RANGE_CHECK)?,
            Value::Str(text) => {
                let byte = text.part(index()?, 1)?.bytes();
                Object::int(i64::from(byte.first().copied().unwrap_or(0)))
            }
            Value::Dict(dict) => {
                let key = ps.key_of(&key)?;
                dict.get(key).ok_or(UNDEFINED)?
            }
            _ => return Err(TYPE_CHECK),
        };
        ps.push(found)
    }),
    ("put", |ps| {
        let value = ps.pop()?;
        let key = ps.pop()?;
        let object = ps.pop()?;
        let index = || {
            let index = key.as_int().ok_or(TYPE_CHECK)?;
            usize::try_from(index).map_err(|_| RANGE_CHECK)
        };
        match &object.value {
            Value::Array(array) => ps.set_item(array, index()?, value),
            Value::Str(text) => text.put(index()?, &[value.as_int().ok_or(TYPE_CHECK)? as u8]),
            Value::Dict(dict) => {
                let key = ps.key_of(&key)?;
                ps.define(dict, key, Some(value))
            }
            _ => Err(TYPE_CHECK),
        }
    }),
    ("getinterval", |ps| {
        let count = ps.pop_size()?;
        let start = ps.pop_size()?;
        let object = ps.pop()?;
        let value = match &object.value {
            Value::Array(array) => Value::Array(array.part(start, count)?),
            Value::Str(text) => Value::Str(text.part(start, count)?),
            _ => return Err(TYPE_CHECK),
        };
        ps.push(Object {
            value,
            exec: object.exec,
        })
    }),
    ("putinterval", |ps| {
        let source = ps.pop()?;
        let start = ps.pop_size()?;
        match (&ps.pop()?.value, &source.value) {
            (Value::Array(array), Value::Array(source)) => {
                ps.spend(source.len / 8)?;
                ps.set_items(array, start, &source.items())
            }
            (Value::Str(text), Value::Str(source)) => {
                ps.spend(source.len / 32)?;
                text.put(start, &source.bytes())
            }
            _ => Err(TYPE_CHECK),
        }
    }),
    ("aload", |ps| {
        let array = ps.pop_array()?;
        ps.spend(array.len)?;
        for item in array.items() {
            ps.push(item)?;
        }
        ps.push(Object::new(Value::Array(array)))
    }),
    ("astore", |ps| {
        let array = ps.pop_array()?;
        ps.spend(array.len)?;
        let start = ps.stack.len().checked_sub(array.len);
        let start = start.ok_or(Signal::Error("stackunderflow"))?;
        let items = ps.stack.split_off(start);
        ps.set_items(&array, 0, &items)?;
        ps.push(Object::new(Value::Array(array)))
    }),
    ("packedarray", |ps| {
        let count = ps.pop_size()?;
        let start = ps.stack.len().checked_sub(count);
        let start = start.ok_or(Signal::Error("stackunderflow"))?;
        ps.reserve(count)?;
        let items = ps.stack.split_off(start);
        ps.push(Object::array(items))
    }),
    ("setpacking", ignore!(1)),
    ("currentpacking", |ps| ps.push_bool(false)),
    ("search", |ps| {
        let wanted = ps.pop_bytes()?;
        let text = pop_text(ps)?;
        let bytes = text.bytes();
        // Each place may agree with the first letters of a long word.
        let each = bytes.len() / 8 + 1;
        ps.spend(each.saturating_mul(wanted.len() / 64 + 1))?;
        let found = if wanted.is_empty() {
            Some(0)
        } else {
            let mut windows = bytes.windows(wanted.len());
            windows.position(|part| part == wanted.as_slice())
        };
        let Some(at) = found else {
            ps.push(Object::new(Value::Str(text)))?;
            return ps.push_bool(false);
        };
        let end = at + wanted.len();
        for part in [
            text.part(end, text.len - end)?,
            text.part(at, wanted.len())?,
            text.part(0, at)?,
        ] {
            ps.push(Object::new(Value::Str(part)))?;
        }
        ps.push_bool(true)
    }),
    ("anchorsearch", |ps| {
        let wanted = ps.pop_bytes()?;
        let text = pop_text(ps)?;
        if !text.bytes().starts_with(&wanted) {
            ps.push(Object::new(Value::Str(text)))?;
            return ps.push_bool(false);
        }
        let rest = text.part(wanted.len(), text.len - wanted.len())?;
        ps.push(Object::new(Value::Str(rest)))?;
        ps.push(Object::new(Value::Str(text.part(0, wanted.len())?)))?;
        ps.push_bool(true)
    }),
    // Dictionaries.
    ("dict", |ps| {
        ps.pop_size()?;
        let dict = ps.new_dict()?;
        ps.push(Object::new(Value::Dict(dict)))
    }),
    (">>", |ps| {
        let items = ps.pop_to_mark()?;
        if items.len() % 2 != 0 {
            return Err(RANGE_CHECK);
        }
        ps.reserve(items.len())?;
        let dict = ps.new_dict()?;
        for pair in items.as_chunks::<2>().0 {
            let key = ps.key_of(&pair[0])?;
            dict.put(key, pair[1].clone());
        }
        ps.push(Object::new(Value::Dict(dict)))
    }),
    ("maxlength", |ps| {
        let dict = ps.pop_dict()?;
        ps.push_int(dict.len() as i64 + 100)
    }),
    ("begin", |ps| {
        let dict = ps.pop_dict()?;
        if ps.dicts.len() > 2000 {
            return Err(Signal::Error("dictstackoverflow"));
        }
        ps.dicts.push(dict);
        Ok(())
    }),
    ("end", |ps| {
        if ps.dicts.len() <= 3 {
            return Err(Signal::Error("dictstackunderflow"));
        }
        ps.dicts.pop();
        Ok(())
    }),
    ("def", |ps| {
        let value = ps.pop()?;
        let key = ps.pop()?;
        let key = ps.key_of(&key)?;
        let dict = ps.dicts.last().cloned();
        dict.map_or(Ok(()), |dict| ps.define(&dict, key, Some(value)))
    }),
    ("store", |ps| {
        let value = ps.pop()?;
        let key = ps.pop()?;
        let key = ps.key_of(&key)?;
        let mut dicts = ps.dicts.iter().rev();
        let dict = dicts.find(|dict| dict.get(key).is_some());
        let dict = dict.or(ps.dicts.last()).cloned();
        dict.map_or(Ok(()), |dict| ps.define(&dict, key, Some(value)))
    }),
    ("load", |ps| {
        let key = ps.pop()?;
        let key = ps.key_of(&key)?;
        let value = ps.dicts.iter().rev().find_map(|dict| dict.get(key));
        ps.push(value.ok_or(UNDEFINED)?)
    }),
    ("undef", |ps| {
        let key = ps.pop()?;
        let dict = ps.pop_dict()?;
        let key = ps.key_of(&key)?;
        ps.define(&dict, key, None)
    }),
    ("known", |ps| {
        let key = ps.pop()?;
        let dict = ps.pop_dict()?;
        let key = ps.key_of(&key)?;
        ps.push_bool(dict.get(key).is_some())
    }),
    ("where", |ps| {
        let key = ps.pop()?;
        let key = ps.key_of(&key)?;
        let mut dicts = ps.dicts.iter().rev();
        match dicts.find(|dict| dict.get(key).is_some()).cloned() {
            Some(dict) => {
                ps.push(Object::new(Value::Dict(dict)))?;
                ps.push_bool(true)
            }
            None => ps.push_bool(false),
        }
    }),
    ("currentdict", |ps| {
        let dict = ps.dicts.last().cloned().ok_or(UNDEFINED)?;
        ps.push(Object::new(Value::Dict(dict)))
    }),
    ("countdictstack", |ps| ps.push_int(ps.dicts.len() as i64)),
    ("dictstack", |ps| {
        let array = ps.pop_array()?;
        let dicts = ps.dicts.iter().cloned().map(Value::Dict);
        let dicts: Vec<_> = dicts.map(Object::new).collect();
        ps.set_items(&array, 0, &dicts)?;
        ps.push(Object::new(Value::Array(array.part(0, dicts.len())?)))
    }),
    ("cleardictstack", |ps| {
        ps.dicts.truncate(3);
        Ok(())
    }),
    ("bind", |ps| {
        let object = ps.pop()?;
        if let Some(array) = object.as_array() {
            bind(ps, array)?;
        }
        ps.push(object)
    }),
    // Files.
    ("currentfile", |ps| {
        let file = ps.current_file();
        ps.push(Object::new(Value::File(file)))
    }),
    ("closefile", |ps| {
        ps.pop_file()?.close();
        Ok(())
    }),
    ("flushfile", |ps| ps.pop_file()?.read(usize::MAX).map(drop)),
    ("resetfile", ignore!(1)),
    ("status", |ps| match ps.pop()?.value {
        Value::File(_) => ps.push_bool(true),
        Value::Str(_) => ps.push_bool(false),
        _ => Err(TYPE_CHECK),
    }),
    ("bytesavailable", |ps| {
        let available = ps.pop_file()?.available()?;
        ps.push_int(available as i64)
    }),
    ("fileposition", |ps| {
        let position = ps.pop_file()?.position();
        ps.push_int(position as i64)
    }),
    ("setfileposition", |ps| {
        let position = ps.pop_size()?;
        ps.pop_file()?.seek(position)
    }),
    ("read", |ps| match ps.pop_file()?.next()? {
        Some(byte) => {
            ps.push_int(i64::from(byte))?;
            ps.push_bool(true)
        }
        None => ps.push_bool(false),
    }),
    ("readstring", |ps| read_into(ps, File::read)),
    ("readhexstring", |ps| read_into(ps, File::read_hex)),
    ("readline", |ps| {
        let text = pop_text(ps)?;
        let file = ps.pop_file()?;
        let mut line = Vec::new();
        let is_whole = loop {
            match file.next()? {
                None => break false,
                Some(b'\n') => break true,
                Some(b'\r') => {
                    if file.peek()? == Some(b'\n') {
                        file.next()?;
                    }
                    break true;
                }
                Some(byte) => line.push(byte),
            }
            if line.len() > text.len {
                return Err(RANGE_CHECK);
            }
        };
        ps.spend(line.len() / 8)?;
        put_text(ps, &text, &line)?;
        ps.push_bool(is_whole)
    }),
    ("token", |ps| {
        let object = ps.pop()?;
        let (file, text) = match &object.value {
            Value::File(file) => (file.clone(), None),
            Value::Str(text) => (File::new(text.bytes()), Some(text)),
            _ => return Err(TYPE_CHECK),
        };
        let dicts = ps.dicts.clone();
        work(dicts.len() / 8);
        let lookup = |name| dicts.iter().rev().find_map(|dict| dict.name(name));
        let Some(token) = crate::scan::scan(&file, &mut ps.names, &lookup)? else {
            return ps.push_bool(false);
        };
        if let Some(text) = text {
            let at = file.position().min(text.len);
            ps.push(Object::new(Value::Str(text.part(at, text.len - at)?)))?;
        }
        ps.push(token)?;
        ps.push_bool(true)
    }),
    ("filter", filter),
    ("eexec", |ps| {
        let file = match ps.pop()?.value {
            Value::File(file) => file,
            Value::Str(text) => File::new(text.bytes()),
            _ => return Err(TYPE_CHECK),
        };
        let file = File::encrypted(&file)?;
        ps.reserve(file.available()?)?;
        ps.push_frame(Frame::File(file))
    }),
    ("file", |_| Err(Signal::Error("undefinedfilename"))),
    ("run", |_| Err(Signal::Error("undefinedfilename"))),
    ("deletefile", |_| Err(Signal::Error("undefinedfilename"))),
    ("print", ignore!(1)),
    ("=", ignore!(1)),
    ("==", ignore!(1)),
    ("stack", |_| Ok(())),
    ("pstack", |_| Ok(())),
    ("flush", |_| Ok(())),
    ("write", ignore!(2)),
    ("writestring", ignore!(2)),
    ("writehexstring", ignore!(2)),
    ("echo", ignore!(1)),
    // Memory and the system.
    ("save", |ps| {
        let level = ps.saved.len();
        save_state(ps, true)?;
        ps.push(Object::new(Value::Save(level)))
    }),
    ("restore", |ps| {
        let Value::Save(level) = ps.pop()?.value else {
            return Err(TYPE_CHECK);
        };
        if level < ps.saved.len() {
            ps.saved.truncate(level + 1);
            if let Some((state, save)) = ps.saved.pop() {
                ps.state = state;
                return save.map_or(Ok(()), |save| ps.restore(save));
            }
        }
        Ok(())
    }),
    ("vmstatus", |ps| {
        ps.push_int(1)?;
        ps.push_int(1_000_000)?;
        ps.push_int(100_000_000)
    }),
    ("vmreclaim", ignore!(1)),
    ("setvmthreshold", ignore!(1)),
    ("setglobal", |ps| {
        ps.is_global = ps.pop_bool()?;
        Ok(())
    }),
    ("currentglobal", |ps| ps.push_bool(ps.is_global)),
    ("setshared", ignore!(1)),
    ("currentshared", |ps| ps.push_bool(false)),
    ("usertime", |ps| ps.push_int(0)),
    ("realtime", |ps| ps.push_int(0)),
    ("setuserparams", ignore!(1)),
    ("setsystemparams", ignore!(1)),
    ("setdevparams", ignore!(2)),
    ("currentuserparams", push_parameters),
    ("currentsystemparams", push_parameters),
    ("setcacheparams", |ps| ps.pop_to_mark().map(drop)),
    ("currentcacheparams", push_mark),
    ("setcachelimit", ignore!(1)),
    ("cachestatus", |ps| (0..7).try_for_each(|_| ps.push_int(0))),
    ("internaldict", |ps| {
        ps.pop()?;
        push_empty_dict(ps)
    }),
    ("defineresource", define_resource),
    ("undefineresource", |ps| {
        let category = pop_name(ps)?;
        let key = ps.pop()?;
        let key = ps.key_of(&key)?;
        let table = ps.resources.get(&category).cloned();
        table.map_or(Ok(()), |table| ps.define(&table, key, None))
    }),
    ("findresource", find_resource),
    ("resourcestatus", |ps| {
        let category = pop_name(ps)?;
        let key = ps.pop()?;
        let is_known = if ps.names.text(category) == "Font" {
            match key.as_name() {
                Some(name) => ps.known_font(name),
                None => false,
            }
        } else {
            let key = ps.key_of(&key)?;
            let table = ps.resources.get(&category);
            table.is_some_and(|table| table.get(key).is_some())
        };
        if is_known {
            ps.push_int(0)?;
            ps.push_int(0)?;
        }
        ps.push_bool(is_known)
    }),
    ("resourceforall", ignore!(4)),
    // Graphics state.
    ("gsave", |ps| save_state(ps, false)),
    ("grestore", |ps| {
        if let Some((state, save)) = ps.saved.last() {
            let (state, is_save) = (state.copy(), save.is_some());
            if !is_save {
                ps.saved.pop();
            }
            ps.state = state;
        }
        Ok(())
    }),
    ("grestoreall", |ps| {
        while let Some((state, save)) = ps.saved.pop() {
            if save.is_some() || ps.saved.is_empty() {
                ps.state = state.copy();
            }
            if save.is_some() {
                ps.saved.push((state, save));
                break;
            }
        }
        Ok(())
    }),
    ("gstate", push_state),
    ("currentgstate", |ps| {
        ps.pop()?;
        push_state(ps)
    }),
    ("setgstate", |ps| {
        let Value::GState(state) = &ps.pop()?.value else {
            return Err(TYPE_CHECK);
        };
        ps.state = state.copy();
        Ok(())
    }),
    ("initgraphics", |ps| {
        let space = ps.state.space_object.clone();
        let font = ps.state.font.take();
        ps.state = GState::new(space);
        ps.state.font = font;
        Ok(())
    }),
    ("setlinewidth", |ps| {
        ps.state.line_width = ps.pop_number()?.abs();
        Ok(())
    }),
    ("currentlinewidth", |ps| ps.push_number(ps.state.line_width)),
    ("setlinecap", |ps| {
        ps.state.cap = style(ps)?;
        Ok(())
    }),
    ("currentlinecap", |ps| ps.push_int(ps.state.cap)),
    ("setlinejoin", |ps| {
        ps.state.join = style(ps)?;
        Ok(())
    }),
    ("currentlinejoin", |ps| ps.push_int(ps.state.join)),
    ("setmiterlimit", |ps| {
        ps.state.miter = ps.pop_number()?;
        Ok(())
    }),
    ("currentmiterlimit", |ps| ps.push_number(ps.state.miter)),
    ("setdash", |ps| {
        let phase = ps.pop_number()?;
        let dash = ps.pop()?.as_numbers().ok_or(TYPE_CHECK)?;
        if dash.iter().any(|length| *length < 0.0)
            || !dash.is_empty() && dash.iter().all(|length| *length == 0.0)
        {
            return Err(RANGE_CHECK);
        }
        if dash.len() > 100 {
            return Err(Signal::Error("limitcheck"));
        }
        // PDF viewers do not take a negative phase.
        let whole: f64 = dash.iter().sum::<f64>() * 2.0;
        ps.state.dash_phase = if phase < 0.0 && whole > 0.0 {
            phase.rem_euclid(whole)
        } else {
            phase
        };
        ps.state.dash = Rc::from(dash);
        Ok(())
    }),
    ("currentdash", |ps| {
        let dash = Object::numbers(&ps.state.dash);
        ps.push(dash)?;
        ps.push_number(ps.state.dash_phase)
    }),
    ("setflat", |ps| {
        ps.state.flatness = ps.pop_number()?;
        Ok(())
    }),
    ("currentflat", |ps| ps.push_number(ps.state.flatness)),
    ("setstrokeadjust", ignore!(1)),
    ("currentstrokeadjust", |ps| ps.push_bool(false)),
    ("setsmoothness", ignore!(1)),
    ("currentsmoothness", |ps| ps.push_number(0.02)),
    ("setoverprint", ignore!(1)),
    ("currentoverprint", |ps| ps.push_bool(false)),
    ("setoverprintmode", ignore!(1)),
    ("currentoverprintmode", |ps| ps.push_int(0)),
    ("setrenderingintent", ignore!(1)),
    ("setscreen", ignore!(3)),
    ("currentscreen", |ps| {
        ps.push_int(60)?;
        ps.push_int(45)?;
        push_procedure(ps)
    }),
    ("setcolorscreen", ignore!(12)),
    ("currentcolorscreen", |ps| {
        for _ in 0..4 {
            ps.push_int(60)?;
            ps.push_int(45)?;
            push_procedure(ps)?;
        }
        Ok(())
    }),
    ("sethalftone", ignore!(1)),
    ("currenthalftone", |ps| {
        let dict = ps.new_dict()?;
        for (name, value) in [("HalftoneType", 1), ("Frequency", 60), ("Angle", 45)] {
            let name = ps.name(name);
            dict.put(Key::Name(name), Object::int(value));
        }
        push_procedure(ps)?;
        let (name, spot) = (ps.name("SpotFunction"), ps.pop()?);
        dict.put(Key::Name(name), spot);
        ps.push(Object::new(Value::Dict(dict)))
    }),
    ("sethalftonephase", ignore!(2)),
    ("currenthalftonephase", |ps| {
        ps.push_int(0)?;
        ps.push_int(0)
    }),
    ("settransfer", |ps| {
        let gray = ps.pop_procedure()?;
        ps.set_transfer(std::array::from_fn(|_| gray.clone()))
    }),
    ("currenttransfer", |ps| match ps.state.transfer.clone() {
        Some(transfer) => ps.push(transfer.procedures[3].clone()),
        None => push_procedure(ps),
    }),
    ("setcolortransfer", |ps| {
        let (gray, blue) = (ps.pop_procedure()?, ps.pop_procedure()?);
        let (green, red) = (ps.pop_procedure()?, ps.pop_procedure()?);
        ps.set_transfer([red, green, blue, gray])
    }),
    ("currentcolortransfer", |ps| {
        let transfer = ps.state.transfer.clone();
        (0..4).try_for_each(|at| match &transfer {
            Some(transfer) => ps.push(transfer.procedures[at].clone()),
            None => push_procedure(ps),
        })
    }),
    ("setblackgeneration", ignore!(1)),
    ("currentblackgeneration", push_procedure),
    ("setundercolorremoval", ignore!(1)),
    ("currentundercolorremoval", push_procedure),
    ("setcolorrendering", ignore!(1)),
    ("currentcolorrendering", push_empty_dict),
    ("findcolorrendering", |ps| {
        ps.pop()?;
        let name = ps.name("DefaultColorRendering");
        ps.push(Object::new(Value::Name(name)))?;
        ps.push_bool(false)
    }),
    // Coordinates.
    ("matrix", |ps| ps.push(Object::numbers(&Matrix::IDENTITY.0))),
    ("identmatrix", |ps| put_matrix(ps, Matrix::IDENTITY)),
    ("initmatrix", |ps| {
        ps.state.ctm = Matrix::IDENTITY;
        Ok(())
    }),
    ("defaultmatrix", |ps| put_matrix(ps, Matrix::IDENTITY)),
    ("currentmatrix", |ps| put_matrix(ps, ps.state.ctm)),
    ("setmatrix", |ps| {
        ps.state.ctm = pop_matrix(ps)?;
        Ok(())
    }),
    ("concat", |ps| {
        let matrix = pop_matrix(ps)?;
        concat(ps, matrix)
    }),
    ("translate", |ps| {
        transform(ps, |[x, y]| Matrix([1.0, 0.0, 0.0, 1.0, x, y]))
    }),
    ("scale", |ps| {
        transform(ps, |[x, y]| Matrix([x, 0.0, 0.0, y, 0.0, 0.0]))
    }),
    ("rotate", |ps| {
        transform(ps, |[angle]| {
            let (sin, cos) = (exact(angle, f64::sin), exact(angle + 90.0, f64::sin));
            Matrix([cos, sin, -sin, cos, 0.0, 0.0])
        })
    }),
    ("concatmatrix", |ps| {
        let target = ps.pop_array()?;
        let (second, first) = (pop_matrix(ps)?, pop_matrix(ps)?);
        store_matrix(ps, target, first.then(second))
    }),
    ("invertmatrix", |ps| {
        let target = ps.pop_array()?;
        let matrix = pop_matrix(ps)?.inverse().ok_or(UNDEFINED_RESULT)?;
        store_matrix(ps, target, matrix)
    }),
    ("transform", |ps| map_point(ps, false, false)),
    ("dtransform", |ps| map_point(ps, false, true)),
    ("itransform", |ps| map_point(ps, true, false)),
    ("idtransform", |ps| map_point(ps, true, true)),
    // Paths.
    ("newpath", |ps| {
        ps.state.new_path();
        Ok(())
    }),
    ("currentpoint", |ps| {
        let point = ps.state.user_point()?;
        ps.push_number(point.x)?;
        ps.push_number(point.y)
    }),
    ("moveto", |ps| {
        let [x, y] = ps.pop_numbers()?;
        let point = ps.state.ctm.checked(x, y)?;
        ps.state.move_to(point);
        Ok(())
    }),
    ("rmoveto", |ps| {
        let point = relative(ps)?;
        ps.state.move_to(point);
        Ok(())
    }),
    ("lineto", |ps| {
        let [x, y] = ps.pop_numbers()?;
        let point = ps.state.ctm.checked(x, y)?;
        ps.reserve(1)?;
        ps.state.line_to(point)
    }),
    ("rlineto", |ps| {
        let point = relative(ps)?;
        ps.reserve(1)?;
        ps.state.line_to(point)
    }),
    ("curveto", |ps| {
        let [x1, y1, x2, y2, x3, y3] = ps.pop_numbers()?;
        let ctm = ps.state.ctm;
        ps.reserve(3)?;
        let (a, b, c) = (
            ctm.checked(x1, y1)?,
            ctm.checked(x2, y2)?,
            ctm.checked(x3, y3)?,
        );
        ps.state.curve_to(a, b, c)
    }),
    ("rcurveto", |ps| {
        let [x1, y1, x2, y2, x3, y3] = ps.pop_numbers()?;
        let from = ps.state.current()?;
        let ctm = ps.state.ctm;
        ps.reserve(3)?;
        let at = |x: f64, y: f64| {
            let by = ctm.apply_vector(x, y);
            Matrix::IDENTITY.checked(from.x + by.x, from.y + by.y)
        };
        let (a, b, c) = (at(x1, y1)?, at(x2, y2)?, at(x3, y3)?);
        ps.state.curve_to(a, b, c)
    }),
    ("arc", |ps| {
        let numbers = ps.pop_numbers()?;
        ps.reserve(12)?;
        ps.state.arc(numbers, false)
    }),
    ("arcn", |ps| {
        let numbers = ps.pop_numbers()?;
        ps.reserve(12)?;
        ps.state.arc(numbers, true)
    }),
    ("arct", |ps| {
        let numbers = ps.pop_numbers()?;
        ps.state.arc_to(numbers).map(drop)
    }),
    ("arcto", |ps| {
        let numbers = ps.pop_numbers()?;
        let points = ps.state.arc_to(numbers)?;
        points
            .into_iter()
            .try_for_each(|value| ps.push_number(value))
    }),
    ("closepath", |ps| {
        ps.state.close_path();
        Ok(())
    }),
    ("flattenpath", |ps| {
        ps.reserve(ps.state.path.len() * 16)?;
        ps.check_room(ps.state.path.len() * 16 * size_of::<Segment>())?;
        ps.state.path = flatten(&ps.state.path);
        Ok(())
    }),
    ("reversepath", |ps| {
        ps.reserve(ps.state.path.len())?;
        ps.state.path = reverse(&ps.state.path);
        Ok(())
    }),
    ("strokepath", |ps| {
        ps.check_room(ps.state.path.len().saturating_mul(16) * size_of::<Segment>())?;
        let outline = stroke_path(&ps.state);
        ps.reserve(outline.len())?;
        let mut last_move = None;
        for seg in &outline {
            if let Segment::Move(p) = *seg {
                last_move = Some(p);
            }
        }
        ps.state.current = outline.last().and_then(|seg| match *seg {
            Segment::Move(p) | Segment::Line(p) | Segment::Curve(_, _, p) => Some(p),
            Segment::Close => last_move,
        });
        if let Some(p) = last_move {
            ps.state.start = p;
        }
        ps.state.path = outline;
        ps.state.is_outline = false;
        Ok(())
    }),
    ("clippath", |ps| {
        let area = clip_area(ps);
        ps.state.path = rectangle(area);
        ps.state.is_outline = false;
        ps.state.start = crate::matrix::Point {
            x: area[0],
            y: area[1],
        };
        ps.state.current = Some(ps.state.start);
        Ok(())
    }),
    ("pathbbox", |ps| {
        ps.state.current()?;
        let [l, b, r, t] = bounds(&ps.state.path).unwrap_or_default();
        let inverse = ps.state.ctm.inverse().ok_or(UNDEFINED_RESULT)?;
        let corners = [(l, b), (r, b), (r, t), (l, t)].map(|(x, y)| inverse.apply(x, y));
        let corners = corners.map(Segment::Line);
        let area = bounds(&corners).unwrap_or_default();
        area.into_iter().try_for_each(|value| ps.push_number(value))
    }),
    ("setbbox", ignore!(4)),
    ("pathforall", path_for_all),
    ("clip", |ps| clip(ps, false)),
    ("eoclip", |ps| clip(ps, true)),
    ("initclip", |ps| {
        ps.state.clip = None;
        Ok(())
    }),
    // What `errordict` has at first.
    ("hlx@handle", |_| Ok(())),
    ("hlx@error", |ps| {
        ps.pop()?;
        Err(Signal::Stop)
    }),
    ("clipsave", |ps| {
        ps.reserve(1)?;
        if ps.state.clips.len() > 5000 {
            return Err(Signal::Error("limitcheck"));
        }
        ps.state.clips.push(ps.state.clip.clone());
        Ok(())
    }),
    ("cliprestore", |ps| {
        if let Some(clip) = ps.state.clips.pop() {
            ps.state.clip = clip;
        }
        Ok(())
    }),
    ("rectclip", |ps| {
        let path = pop_rectangles(ps)?;
        ps.state.new_path();
        ps.state.path = path;
        clip(ps, false)?;
        ps.state.new_path();
        Ok(())
    }),
    // Painting.
    ("fill", |ps| fill(ps, false)),
    ("eofill", |ps| fill(ps, true)),
    ("stroke", |ps| {
        if ps.can_draw() {
            ps.output.stroke(&ps.state)?;
        }
        ps.state.new_path();
        Ok(())
    }),
    // Paths as values.
    ("upath", user_path),
    ("uappend", |ps| {
        let path = ps.pop()?;
        append_user_path(ps, &path)
    }),
    ("ufill", |ps| with_user_path(ps, |ps| fill(ps, false))),
    ("ueofill", |ps| with_user_path(ps, |ps| fill(ps, true))),
    ("ustroke", |ps| {
        let matrix = pop_pen(ps);
        with_user_path(ps, |ps| {
            if let Some(matrix) = matrix {
                ps.state.ctm = matrix.then(ps.state.ctm);
            }
            if ps.can_draw() {
                ps.output.stroke(&ps.state)?;
            }
            Ok(())
        })
    }),
    ("ucache", |_| Ok(())),
    ("setucacheparams", |ps| ps.pop_to_mark().map(drop)),
    ("rectfill", |ps| {
        let path = pop_rectangles(ps)?;
        let outer = std::mem::replace(&mut ps.state.path, path);
        let result = if ps.can_draw() {
            ps.output.fill(&ps.state, false)
        } else {
            Ok(())
        };
        ps.state.path = outer;
        result
    }),
    ("rectstroke", |ps| {
        let is_matrix = ps.stack.last().and_then(Object::as_array);
        let is_matrix = is_matrix.is_some_and(|array| array.len == 6)
            && ps.stack.len() >= 2
            && ps.stack[ps.stack.len() - 2].as_number().is_some();
        let ctm = ps.state.ctm;
        let pen = if is_matrix {
            pop_matrix(ps)?
        } else {
            Matrix::IDENTITY
        };
        let path = pop_rectangles(ps)?;
        let outer = std::mem::replace(&mut ps.state.path, path);
        ps.state.ctm = pen.then(ctm);
        let result = if ps.can_draw() {
            ps.output.stroke(&ps.state)
        } else {
            Ok(())
        };
        ps.state.path = outer;
        ps.state.ctm = ctm;
        result
    }),
    ("erasepage", |_| Ok(())),
    ("shfill", |ps| {
        let shading = ps.pop_dict()?;
        if ps.can_draw()
            && let Some(shading) = ps.write_shading(&shading)?
        {
            ps.output.shade(&ps.state, shading)?;
        }
        Ok(())
    }),
    ("image", |ps| ps.image()),
    ("imagemask", |ps| ps.image_mask()),
    ("colorimage", |ps| ps.color_image()),
    // The page.
    ("showpage", |ps| {
        // Files may begin a page and only then draw.
        if ps.output.has_marks && ps.page.is_none() {
            Err(Signal::Quit)
        } else {
            Ok(())
        }
    }),
    ("copypage", |_| Ok(())),
    ("hlx@content", |ps| ps.place_content()),
    ("hlx@text", |ps| ps.place_text()),
    ("hlx@font", |ps| ps.push_page_font()),
    ("pdfmark", |ps| ps.pdf_mark()),
    ("setpagedevice", ignore!(1)),
    ("currentpagedevice", |ps| {
        let dict = ps.new_dict()?;
        let size = [ps.area[2], ps.area[3]];
        let name = ps.name("PageSize");
        dict.put(Key::Name(name), Object::numbers(&size));
        ps.push(Object::new(Value::Dict(dict)))
    }),
    ("nulldevice", |ps| {
        ps.state.has_no_device = true;
        Ok(())
    }),
    ("letter", |_| Ok(())),
    ("a4", |_| Ok(())),
    // Colour.
    ("setgray", |ps| {
        let parts: [f64; 1] = ps.pop_numbers()?;
        ps.set_device_color("DeviceGray", Space::Gray, &parts)
    }),
    ("setrgbcolor", |ps| {
        let parts: [f64; 3] = ps.pop_numbers()?;
        ps.set_device_color("DeviceRGB", Space::Rgb, &parts)
    }),
    ("sethsbcolor", |ps| {
        let parts = ps.pop_numbers()?.map(|part: f64| part.clamp(0.0, 1.0));
        ps.set_device_color("DeviceRGB", Space::Rgb, &hsb_to_rgb(parts))
    }),
    ("setcmykcolor", |ps| {
        let parts: [f64; 4] = ps.pop_numbers()?;
        ps.set_device_color("DeviceCMYK", Space::Cmyk, &parts)
    }),
    ("currentgray", |ps| ps.push_number(current_color(ps).gray())),
    ("currentrgbcolor", |ps| {
        let parts = current_color(ps).rgb();
        parts.into_iter().try_for_each(|part| ps.push_number(part))
    }),
    ("currenthsbcolor", |ps| {
        let parts = rgb_to_hsb(current_color(ps).rgb());
        parts.into_iter().try_for_each(|part| ps.push_number(part))
    }),
    ("currentcmykcolor", |ps| {
        let parts = current_color(ps).cmyk();
        parts.into_iter().try_for_each(|part| ps.push_number(part))
    }),
    ("setcolorspace", |ps| {
        let space = ps.pop()?;
        ps.set_space(space)
    }),
    ("currentcolorspace", |ps| {
        ps.push(ps.state.space_object.clone())
    }),
    ("setcolor", |ps| {
        if let Space::Pattern(base) = &ps.state.space {
            let count = base.as_ref().map_or(0, |base| base.components());
            let pattern = ps.pop_dict()?;
            // Colored patterns take no other operands, whatever the space says.
            let is_colored = ps.number_entry(&pattern, "PaintType") != Some(2.0);
            let parts = ps.pop_parts(if is_colored { 0 } else { count })?;
            return ps.set_pattern(pattern, &parts);
        }
        let parts = ps.pop_parts(ps.state.space.components())?;
        ps.set_color(&parts)
    }),
    ("currentcolor", |ps| {
        for part in ps.state.components.clone() {
            ps.push_number(part)?;
        }
        match ps.state.pattern.clone() {
            Some(pattern) => ps.push(Object::new(Value::Dict(pattern))),
            None => Ok(()),
        }
    }),
    ("makepattern", |ps| ps.make_pattern()),
    ("setpattern", |ps| {
        let pattern = ps.pop_dict()?;
        let is_uncolored = ps.number_entry(&pattern, "PaintType") == Some(2.0);
        let parts = if is_uncolored {
            ps.pop_parts(ps.state.space.components())?
        } else {
            Vec::new()
        };
        if !matches!(ps.state.space, Space::Pattern(_)) {
            let base = (is_uncolored).then(|| Rc::new(ps.state.space.clone()));
            let name = ps.name("Pattern");
            let mut object = vec![Object::new(Value::Name(name))];
            if is_uncolored {
                object.push(ps.state.space_object.clone());
            }
            ps.state.space = Space::Pattern(base);
            ps.state.space_object = Object::array(object);
        }
        ps.set_pattern(pattern, &parts)
    }),
    // Fonts.
    ("findfont", |ps| {
        let key = ps.pop()?;
        let font = ps.find_font(&key)?;
        ps.push(font)
    }),
    ("definefont", |ps| {
        let (font, key) = (ps.pop()?, ps.pop()?);
        let font = ps.define_font(&key, font)?;
        ps.push(font)
    }),
    ("undefinefont", ignore!(1)),
    ("scalefont", |ps| {
        let size = ps.pop_number()?;
        let font = ps.pop_dict()?;
        let font = ps.make_font(&font, Matrix([size, 0.0, 0.0, size, 0.0, 0.0]))?;
        ps.push(Object::new(Value::Dict(font)))
    }),
    ("makefont", |ps| {
        let matrix = pop_matrix(ps)?;
        let font = ps.pop_dict()?;
        let font = ps.make_font(&font, matrix)?;
        ps.push(Object::new(Value::Dict(font)))
    }),
    ("setfont", |ps| {
        ps.state.font = Some(ps.pop_dict()?);
        Ok(())
    }),
    ("selectfont", |ps| {
        let scale = ps.pop()?;
        let key = ps.pop()?;
        let matrix = match scale.as_number() {
            Some(size) => Matrix([size, 0.0, 0.0, size, 0.0, 0.0]),
            None => {
                let numbers = scale.as_numbers().ok_or(TYPE_CHECK)?;
                Matrix::from_slice(&numbers).ok_or(RANGE_CHECK)?
            }
        };
        let font = ps.find_font(&key)?;
        let font = ps.make_font(font.as_dict().ok_or(TYPE_CHECK)?, matrix)?;
        ps.state.font = Some(font);
        Ok(())
    }),
    ("currentfont", |ps| {
        let font = ps.state.font.clone().map_or(Value::Null, Value::Dict);
        ps.push(Object::new(font))
    }),
    ("rootfont", |ps| {
        let font = ps.state.font.clone().map_or(Value::Null, Value::Dict);
        ps.push(Object::new(font))
    }),
    ("setcharwidth", |ps| {
        let [x, y] = ps.pop_numbers()?;
        ps.glyph_width = Some((x, y));
        Ok(())
    }),
    ("setcachedevice", |ps| {
        let [x, y, ..]: [f64; 6] = ps.pop_numbers()?;
        ps.glyph_width = Some((x, y));
        Ok(())
    }),
    ("setcachedevice2", |ps| {
        let [x, y, ..]: [f64; 10] = ps.pop_numbers()?;
        ps.glyph_width = Some((x, y));
        Ok(())
    }),
    ("show", |ps| {
        let text = ps.pop_bytes()?;
        ps.show(&text, &Spacing::default(), Mode::Show)
    }),
    ("ashow", |ps| {
        let text = ps.pop_bytes()?;
        let [x, y] = ps.pop_numbers()?;
        let spacing = Spacing {
            each: (x, y),
            ..Spacing::default()
        };
        ps.show(&text, &spacing, Mode::Show)
    }),
    ("widthshow", |ps| {
        let text = ps.pop_bytes()?;
        let code = ps.pop_int()?;
        let [x, y] = ps.pop_numbers()?;
        let spacing = Spacing {
            one: Some((code, (x, y))),
            ..Spacing::default()
        };
        ps.show(&text, &spacing, Mode::Show)
    }),
    ("awidthshow", |ps| {
        let text = ps.pop_bytes()?;
        let each: [f64; 2] = ps.pop_numbers()?;
        let code = ps.pop_int()?;
        let [x, y] = ps.pop_numbers()?;
        let spacing = Spacing {
            each: (each[0], each[1]),
            one: Some((code, (x, y))),
            ..Spacing::default()
        };
        ps.show(&text, &spacing, Mode::Show)
    }),
    ("kshow", |ps| {
        let text = ps.pop_bytes()?;
        let between = ps.pop_procedure()?;
        let spacing = Spacing {
            between: Some(between),
            ..Spacing::default()
        };
        ps.show(&text, &spacing, Mode::Show)
    }),
    ("cshow", |ps| {
        let text = ps.pop_bytes()?;
        let body = ps.pop_procedure()?;
        ps.show_characters(&text, &body)
    }),
    ("xshow", |ps| {
        show_at(ps, |numbers| numbers.iter().map(|x| (*x, 0.0)).collect())
    }),
    ("yshow", |ps| {
        show_at(ps, |numbers| numbers.iter().map(|y| (0.0, *y)).collect())
    }),
    ("xyshow", |ps| {
        show_at(ps, |numbers| {
            let pairs = numbers.as_chunks::<2>().0.iter();
            pairs.map(|pair| (pair[0], pair[1])).collect()
        })
    }),
    ("glyphshow", |ps| {
        let name = ps.pop()?;
        ps.show_name(&name, Mode::Show)
    }),
    ("stringwidth", |ps| {
        let text = ps.pop_bytes()?;
        let current = ps.state.current;
        // Without a scale, no width comes out of the inverse matrix.
        let inverse = ps.state.ctm.inverse().ok_or(UNDEFINED_RESULT)?;
        let origin = crate::matrix::Point { x: 0.0, y: 0.0 };
        ps.state.current = Some(origin);
        let result = ps.show(&text, &Spacing::default(), Mode::Measure);
        let end = ps.state.current.unwrap_or(origin);
        ps.state.current = current;
        result?;
        let width = inverse.apply_vector(end.x, end.y);
        ps.push_number(width.x)?;
        ps.push_number(width.y)
    }),
    ("charpath", |ps| {
        ps.pop_bool()?;
        let text = ps.pop_bytes()?;
        ps.show(&text, &Spacing::default(), Mode::Outline)
    }),
];

// ----- Helpers ----------------------------------------------------------------------------------

fn push_mark(ps: &mut Interpreter<'_>) -> Res {
    ps.push(Object::new(Value::Mark))
}

/// Limits that programs look up, none of which exists here.
fn push_parameters(ps: &mut Interpreter<'_>) -> Res {
    let dict = ps.new_dict()?;
    const NAMES: &str = "MaxFontItem MinFontCompress MaxUPathItem MaxFormItem MaxPatternItem \
        MaxScreenItem MaxOpStack MaxDictStack MaxExecStack MaxLocalVM VMReclaim VMThreshold \
        MaxSuperScreen MaxFontCache MaxUPathCache MaxFormCache MaxPatternCache \
        MaxScreenStorage MaxDisplayList MaxOutlineCache";
    for name in NAMES.split_ascii_whitespace() {
        let name = ps.name(name);
        dict.put(Key::Name(name), Object::int(1_000_000));
    }
    ps.push(Object::new(Value::Dict(dict)))
}

fn push_empty_dict(ps: &mut Interpreter<'_>) -> Res {
    let dict = ps.new_dict()?;
    ps.push(Object::new(Value::Dict(dict)))
}

fn push_procedure(ps: &mut Interpreter<'_>) -> Res {
    let mut procedure = Object::array(Vec::new());
    procedure.exec = true;
    ps.push(procedure)
}

fn pop_text(ps: &mut Interpreter<'_>) -> Res<Text> {
    match ps.pop()?.value {
        Value::Str(text) => Ok(text),
        _ => Err(TYPE_CHECK),
    }
}

/// Puts `bytes` into `text` and pushes the part of it that they fill.
fn put_text(ps: &mut Interpreter<'_>, text: &Text, bytes: &[u8]) -> Res {
    text.put(0, bytes)?;
    ps.push(Object::new(Value::Str(text.part(0, bytes.len())?)))
}

fn pop_name(ps: &mut Interpreter<'_>) -> Res<u32> {
    ps.pop()?.as_name().ok_or(TYPE_CHECK)
}

/// The sine of an angle in degrees, without rounding errors at right angles.
fn exact(degrees: f64, function: fn(f64) -> f64) -> f64 {
    let turned = degrees.rem_euclid(360.0);
    match turned {
        0.0 | 180.0 => 0.0,
        90.0 => 1.0,
        270.0 => -1.0,
        _ => function(turned.to_radians()),
    }
}

fn arithmetic(
    ps: &mut Interpreter<'_>,
    integers: fn(i64, i64) -> Option<i64>,
    reals: fn(f64, f64) -> f64,
) -> Res {
    let (b, a) = (ps.pop()?, ps.pop()?);
    if let (Value::Int(a), Value::Int(b)) = (&a.value, &b.value)
        && let Some(result) = integers(*a, *b)
    {
        return ps.push_int(result);
    }
    match (a.as_number(), b.as_number()) {
        (Some(a), Some(b)) => ps.push_number(reals(a, b)),
        _ => Err(TYPE_CHECK),
    }
}

fn integers(ps: &mut Interpreter<'_>, apply: fn(i64, i64) -> Option<i64>) -> Res {
    let (b, a) = (ps.pop_int()?, ps.pop_int()?);
    ps.push_int(apply(a, b).ok_or(UNDEFINED_RESULT)?)
}

/// Applies a function whose result for an integer is an integer.
fn unary(ps: &mut Interpreter<'_>, apply: fn(f64) -> f64) -> Res {
    let object = ps.pop()?;
    let result = apply(object.as_number().ok_or(TYPE_CHECK)?);
    if matches!(object.value, Value::Int(_)) {
        ps.push_int(result as i64)
    } else {
        ps.push_number(result)
    }
}

fn same(ps: &Interpreter<'_>, a: &Object, b: &Object) -> bool {
    match (&a.value, &b.value) {
        // A name and a string with the same letters are equal.
        (Value::Name(name), Value::Str(text)) | (Value::Str(text), Value::Name(name)) => {
            *ps.names.get(*name) == *text.bytes()
        }
        _ => a.same(b),
    }
}

fn compare(ps: &mut Interpreter<'_>, test: fn(std::cmp::Ordering) -> bool) -> Res {
    let (b, a) = (ps.pop()?, ps.pop()?);
    let order = match (a.as_number(), b.as_number()) {
        (Some(a), Some(b)) => a.partial_cmp(&b),
        _ => a.as_bytes().zip(b.as_bytes()).map(|(a, b)| a.cmp(&b)),
    };
    ps.push_bool(test(order.ok_or(TYPE_CHECK)?))
}

fn logic(ps: &mut Interpreter<'_>, apply: fn(i64, i64) -> i64) -> Res {
    match (ps.pop()?.value, ps.pop()?.value) {
        (Value::Bool(b), Value::Bool(a)) => ps.push_bool(apply(a.into(), b.into()) != 0),
        (Value::Int(b), Value::Int(a)) => ps.push_int(apply(a, b)),
        _ => Err(TYPE_CHECK),
    }
}

/// Takes a number, or a string with one.
fn convert(ps: &mut Interpreter<'_>) -> Res<f64> {
    let object = ps.pop()?;
    if let Some(bytes) = object.as_bytes() {
        let number = parse_number(bytes.trim_ascii());
        return number.and_then(|n| n.as_number()).ok_or(TYPE_CHECK);
    }
    object.as_number().ok_or(TYPE_CHECK)
}

fn write_object(ps: &Interpreter<'_>, object: &Object) -> Vec<u8> {
    match &object.value {
        Value::Int(value) => value.to_string().into_bytes(),
        Value::Real(value) => write_real(*value).into_bytes(),
        Value::Bool(value) => value.to_string().into_bytes(),
        Value::Name(name) => ps.names.get(*name).to_vec(),
        Value::Op(index) => OPERATORS.get(*index).map_or("", |(name, _)| name).into(),
        Value::Str(text) => text.bytes(),
        _ => b"--nostringval--".to_vec(),
    }
}

/// Writes a number with six digits, as printers do.
fn write_real(value: f64) -> String {
    let text = format!("{value:.5e}");
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |text: &str| {
        let is_long = text.contains('.');
        let text = if is_long {
            text.trim_end_matches('0').trim_end_matches('.')
        } else {
            text
        };
        text.to_owned()
    };
    if !(-4..6).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        return format!("{}e{sign}{:02}", trim(digits), exponent.abs());
    }
    let places = (5 - exponent).unsigned_abs() as usize;
    let text = trim(&format!("{value:.places$}"));
    if text.contains('.') {
        text
    } else {
        format!("{text}.0")
    }
}

fn copy(ps: &mut Interpreter<'_>) -> Res {
    let top = ps.pop()?;
    if let Value::Int(_) = top.value {
        let count = top.as_int().and_then(|count| usize::try_from(count).ok());
        let start = ps.stack.len().checked_sub(count.ok_or(RANGE_CHECK)?);
        let start = start.ok_or(Signal::Error("stackunderflow"))?;
        ps.spend(ps.stack.len() - start)?;
        for at in start..ps.stack.len() {
            ps.push(ps.stack[at].clone())?;
        }
        return Ok(());
    }
    let source = ps.pop()?;
    let value = match (&source.value, &top.value) {
        (Value::Array(source), Value::Array(target)) => {
            ps.spend(source.len)?;
            ps.set_items(target, 0, &source.items())?;
            Value::Array(target.part(0, source.len)?)
        }
        (Value::Str(source), Value::Str(target)) => {
            ps.spend(source.len / 8)?;
            target.put(0, &source.bytes())?;
            Value::Str(target.part(0, source.len)?)
        }
        (Value::Dict(source), Value::Dict(target)) => {
            ps.reserve(source.len())?;
            for (key, value) in source.entries() {
                ps.define(target, key, Some(value))?;
            }
            Value::Dict(target.clone())
        }
        (Value::GState(_), Value::GState(_)) => source.value.clone(),
        _ => return Err(TYPE_CHECK),
    };
    ps.push(Object {
        value,
        exec: top.exec,
    })
}

fn for_all(ps: &mut Interpreter<'_>) -> Res {
    let body = ps.pop_procedure()?;
    if let Some(Value::Str(text)) = ps.stack.last().map(|object| &object.value) {
        ps.check_room(text.len * size_of::<Object>())?;
    }
    let (mut values, per_turn): (Vec<Object>, usize) = match ps.pop()?.value {
        Value::Array(array) => (array.items(), 1),
        Value::Str(text) => {
            let bytes = text.bytes();
            let bytes = bytes.into_iter().map(|byte| Object::int(i64::from(byte)));
            (bytes.collect(), 1)
        }
        Value::Dict(dict) => {
            let entries = dict.entries().into_iter();
            let entries = entries.flat_map(|(key, value)| [ps.object_of(key), value]);
            (entries.collect(), 2)
        }
        _ => return Err(TYPE_CHECK),
    };
    ps.spend(values.len())?;
    values.reverse();
    let charge = Charge::new(values.len() * size_of::<Object>());
    ps.push_frame(Frame::Each {
        values,
        per_turn,
        body,
        _charge: charge,
    })
}

/// Replaces names of operators by the operators.
fn bind(ps: &mut Interpreter<'_>, array: &Array) -> Res {
    let mut waiting = vec![array.clone()];
    while let Some(array) = waiting.pop() {
        ps.spend(array.len + 1)?;
        for at in 0..array.len {
            let Some(object) = array.get(at).filter(|object| object.exec) else {
                continue;
            };
            match &object.value {
                Value::Name(name) => {
                    let value = ps.lookup(*name);
                    if let Some(operator) = value.filter(|v| matches!(v.value, Value::Op(_))) {
                        array.put(at, &[operator])?;
                    }
                }
                Value::Array(inner) => waiting.push(inner.clone()),
                _ => {}
            }
        }
    }
    Ok(())
}

fn read_into(ps: &mut Interpreter<'_>, read: fn(&File, usize) -> Res<Vec<u8>>) -> Res {
    let text = pop_text(ps)?;
    let file = ps.pop_file()?;
    if text.len == 0 {
        return Err(RANGE_CHECK);
    }
    let bytes = read(&file, text.len)?;
    ps.spend(bytes.len() / 32)?;
    let is_full = bytes.len() == text.len;
    put_text(ps, &text, &bytes)?;
    ps.push_bool(is_full)
}

fn filter(ps: &mut Interpreter<'_>) -> Res {
    let name = pop_name(ps)?;
    let name = ps.names.text(name);
    let mut options = None;
    let is_dict = |object: Option<&Object>| object.is_some_and(|o| o.as_dict().is_some());
    let mut filter = match name.as_str() {
        "SubFileDecode" => {
            if is_dict(ps.stack.last()) {
                options = Some(ps.pop_dict()?);
                Filter::SubFile {
                    count: 0,
                    mark: Vec::new(),
                }
            } else {
                let mark = ps.pop_bytes()?;
                let count = ps.pop_size()?;
                Filter::SubFile { count, mark }
            }
        }
        "ASCIIHexDecode" => Filter::AsciiHex,
        "ASCII85Decode" => Filter::Ascii85,
        "RunLengthDecode" => Filter::RunLength,
        "DCTDecode" => Filter::Jpeg,
        "LZWDecode" => Filter::Lzw {
            early: true,
            predictor: read_predictor(ps, None),
        },
        "FlateDecode" => Filter::Flate(read_predictor(ps, None)),
        "ReusableStreamDecode" => Filter::SubFile {
            count: 0,
            mark: Vec::new(),
        },
        "CCITTFaxDecode" => Filter::Fax(Fax::default()),
        "NullEncode" | "JBIG2Decode" => Filter::Unknown,
        _ => return Err(UNDEFINED),
    };
    if is_dict(ps.stack.last()) {
        options = Some(ps.pop_dict()?);
    }
    if let Some(options) = &options {
        match &mut filter {
            Filter::Flate(predictor) => *predictor = read_predictor(ps, Some(options)),
            Filter::Lzw { early, predictor } => {
                *early = ps.number_entry(options, "EarlyChange") != Some(0.0);
                *predictor = read_predictor(ps, Some(options));
            }
            Filter::Fax(fax) => {
                let mut number = |name| ps.number_entry(options, name);
                let size = |value: Option<f64>, other| value.map_or(other, |v| v as u32);
                fax.kind = number("K").unwrap_or(0.0) as i64;
                fax.columns = size(number("Columns"), 1728).min(100_000);
                fax.rows = size(number("Rows"), 0).min(100_000);
                let mut flag = |name, other| {
                    let value = ps.entry(options, name).map(|object| object.value);
                    match value {
                        Some(Value::Bool(value)) => value,
                        _ => other,
                    }
                };
                fax.end_of_line = flag("EndOfLine", false);
                fax.end_of_block = flag("EndOfBlock", true);
                fax.is_aligned = flag("EncodedByteAlign", false);
                fax.black_is_1 = flag("BlackIs1", false);
            }
            Filter::SubFile { count, mark } if name == "SubFileDecode" => {
                *count = ps.number_entry(options, "EODCount").unwrap_or(0.0).max(0.0) as usize;
                let text = ps
                    .entry(options, "EODString")
                    .and_then(|text| text.as_bytes());
                *mark = text.unwrap_or_default();
            }
            _ => {}
        }
    }
    let source = ps.pop()?;
    let source = if source.is_procedure() {
        let (file, saw_eod) = ps.read_procedure_for_filter(&source, &filter)?;
        if !saw_eod && ps.current_file().available()? == 0 {
            ps.warn("a filter on a procedure takes the rest of the figure".to_owned());
        }
        file
    } else {
        ps.read_all(&source)?
    };
    let file = File::filtered(&source, filter)?;
    ps.push(Object::new(Value::File(file)))
}

fn read_predictor(ps: &mut Interpreter<'_>, options: Option<&Dict>) -> Predictor {
    let mut number = |name, default: f64| {
        let value = options.and_then(|options| ps.number_entry(options, name));
        value.unwrap_or(default).clamp(0.0, 1e6)
    };
    Predictor {
        kind: number("Predictor", 1.0) as i64,
        columns: number("Columns", 1.0) as usize,
        colors: number("Colors", 1.0) as usize,
        bits: number("BitsPerComponent", 8.0) as usize,
    }
}

fn define_resource(ps: &mut Interpreter<'_>) -> Res {
    let category = pop_name(ps)?;
    let (value, key) = (ps.pop()?, ps.pop()?);
    if ps.names.text(category) == "Font" {
        let font = ps.define_font(&key, value)?;
        return ps.push(font);
    }
    let key = ps.key_of(&key)?;
    if !ps.resources.contains_key(&category) {
        let table = ps.new_dict()?;
        ps.resources.insert(category, table);
    }
    if let Some(table) = ps.resources.get(&category).cloned() {
        ps.define(&table, key, Some(value.clone()))?;
    }
    ps.push(value)
}

fn find_resource(ps: &mut Interpreter<'_>) -> Res {
    let category = pop_name(ps)?;
    let key = ps.pop()?;
    let category_name = ps.names.text(category);
    if category_name == "Font" {
        let font = ps.find_font(&key)?;
        return ps.push(font);
    }
    let key = ps.key_of(&key)?;
    let table = ps.resources.get(&category);
    if let Some(value) = table.and_then(|table| table.get(key)) {
        return ps.push(value);
    }
    if category_name == "Category" || category_name == "ProcSet" && ps.key_is(key, "CIDInit") {
        return push_empty_dict(ps);
    }
    Err(Signal::Error("undefinedresource"))
}

impl Interpreter<'_> {
    fn key_is(&self, key: Key, name: &str) -> bool {
        matches!(key, Key::Name(known) if self.names.text(known) == name)
    }
}

// ----- Graphics ---------------------------------------------------------------------------------

fn save_state(ps: &mut Interpreter<'_>, is_save: bool) -> Res {
    if ps.saved.len() > 5000 {
        return Err(Signal::Error("limitcheck"));
    }
    let state = ps.copy_state()?;
    let save = is_save.then(|| ps.save());
    ps.saved.push((state, save));
    Ok(())
}

fn push_state(ps: &mut Interpreter<'_>) -> Res {
    let state = ps.copy_state()?;
    ps.push(Object::new(Value::GState(Rc::new(state))))
}

fn style(ps: &mut Interpreter<'_>) -> Res<i64> {
    match ps.pop_int()? {
        style @ 0..=2 => Ok(style),
        _ => Err(RANGE_CHECK),
    }
}

fn pop_matrix(ps: &mut Interpreter<'_>) -> Res<Matrix> {
    let numbers = ps.pop()?.as_numbers().ok_or(TYPE_CHECK)?;
    Matrix::from_slice(&numbers).ok_or(RANGE_CHECK)
}

fn store_matrix(ps: &mut Interpreter<'_>, target: Array, matrix: Matrix) -> Res {
    if target.len < 6 {
        return Err(RANGE_CHECK);
    }
    ps.set_items(&target, 0, &matrix.0.map(Object::number))?;
    ps.push(Object::new(Value::Array(target)))
}

fn put_matrix(ps: &mut Interpreter<'_>, matrix: Matrix) -> Res {
    let target = ps.pop_array()?;
    store_matrix(ps, target, matrix)
}

fn concat(ps: &mut Interpreter<'_>, matrix: Matrix) -> Res {
    let ctm = matrix.then(ps.state.ctm);
    if ctm
        .0
        .iter()
        .any(|value| !value.is_finite() || value.abs() > 1e12)
    {
        return Err(UNDEFINED_RESULT);
    }
    ps.state.ctm = ctm;
    Ok(())
}

/// `x y translate`, or `x y matrix translate`, which only fills the matrix.
fn transform<const N: usize>(ps: &mut Interpreter<'_>, make: fn([f64; N]) -> Matrix) -> Res {
    if ps
        .stack
        .last()
        .is_some_and(|object| object.as_array().is_some())
    {
        let target = ps.pop_array()?;
        let matrix = make(ps.pop_numbers()?);
        return store_matrix(ps, target, matrix);
    }
    let matrix = make(ps.pop_numbers()?);
    concat(ps, matrix)
}

fn map_point(ps: &mut Interpreter<'_>, is_inverse: bool, is_vector: bool) -> Res {
    let is_own = ps
        .stack
        .last()
        .is_some_and(|object| object.as_array().is_some());
    let matrix = if is_own {
        pop_matrix(ps)?
    } else {
        ps.state.ctm
    };
    let matrix = if is_inverse {
        matrix.inverse().ok_or(UNDEFINED_RESULT)?
    } else {
        matrix
    };
    let [x, y] = ps.pop_numbers()?;
    let point = if is_vector {
        matrix.apply_vector(x, y)
    } else {
        matrix.apply(x, y)
    };
    ps.push_number(point.x)?;
    ps.push_number(point.y)
}

fn relative(ps: &mut Interpreter<'_>) -> Res<crate::matrix::Point> {
    let [x, y] = ps.pop_numbers()?;
    let from = ps.state.current()?;
    let by = ps.state.ctm.apply_vector(x, y);
    Matrix::IDENTITY.checked(from.x + by.x, from.y + by.y)
}

fn rectangle([l, b, r, t]: [f64; 4]) -> Vec<Segment> {
    let at = |x, y| crate::matrix::Point { x, y };
    vec![
        Segment::Move(at(l, b)),
        Segment::Line(at(r, b)),
        Segment::Line(at(r, t)),
        Segment::Line(at(l, t)),
        Segment::Close,
    ]
}

/// `x y width height`, or an array with several of these.
fn pop_rectangles(ps: &mut Interpreter<'_>) -> Res<Vec<Segment>> {
    let numbers = if ps
        .stack
        .last()
        .is_some_and(|object| object.as_array().is_some())
    {
        ps.pop()?.as_numbers().ok_or(TYPE_CHECK)?
    } else {
        ps.pop_numbers::<4>()?.to_vec()
    };
    ps.reserve(numbers.len())?;
    let ctm = ps.state.ctm;
    let mut path = Vec::new();
    for part in numbers.as_chunks::<4>().0 {
        let (x, y, width, height) = (part[0], part[1], part[2], part[3]);
        path.push(Segment::Move(ctm.checked(x, y)?));
        path.push(Segment::Line(ctm.checked(x + width, y)?));
        path.push(Segment::Line(ctm.checked(x + width, y + height)?));
        path.push(Segment::Line(ctm.checked(x, y + height)?));
        path.push(Segment::Close);
    }
    Ok(path)
}

/// The box around what all clips together leave.
fn clip_area(ps: &Interpreter<'_>) -> [f64; 4] {
    // The page may be larger than the figure says, so its box is no clip.
    ps.state.clip.as_ref().map_or(ps.area, |clip| clip.area)
}

fn clip(ps: &mut Interpreter<'_>, even_odd: bool) -> Res {
    if ps.state.is_outline {
        ps.warn("a clip along the outline of a line is ignored".to_owned());
        return Ok(());
    }
    ps.reserve(ps.state.path.len())?;
    let bytes = ps.state.path.len() * size_of::<Segment>() + size_of::<Clip>();
    ps.check_room(bytes)?;
    let mut area = bounds(&ps.state.path).unwrap_or_default();
    if let Some(outer) = &ps.state.clip {
        let ([l, b, r, t], other) = (area, outer.area);
        let (l, b) = (l.max(other[0]), b.max(other[1]));
        area = [l, b, r.min(other[2]).max(l), t.min(other[3]).max(b)];
    }
    let outer = ps.state.clip.take();
    let has_lines = |segment: &Segment| matches!(segment, Segment::Line(_) | Segment::Curve(..));
    let is_empty =
        outer.as_ref().is_some_and(|clip| clip.is_empty) || !ps.state.path.iter().any(has_lines);
    let depth = outer.as_ref().map_or(0, |clip| clip.depth) + 1;
    if depth > 10_000 {
        return Err(Signal::Limit);
    }
    ps.state.clip = Some(Rc::new(Clip {
        path: ps.state.path.clone(),
        even_odd,
        outer,
        depth,
        is_empty,
        area,
        _charge: Charge::new(bytes),
    }));
    Ok(())
}

fn fill(ps: &mut Interpreter<'_>, even_odd: bool) -> Res {
    if ps.can_draw() {
        if ps.state.is_outline {
            ps.output.stroke(&ps.state)?;
        } else {
            ps.output.fill(&ps.state, even_odd)?;
        }
    }
    ps.state.new_path();
    Ok(())
}

fn user_path(ps: &mut Interpreter<'_>) -> Res {
    ps.pop_bool()?;
    let inverse = ps.state.ctm.inverse().ok_or(UNDEFINED_RESULT)?;
    let path = ps.state.path.clone();
    ps.reserve(path.len() * 7)?;
    let mut items = Vec::new();
    let names = ["setbbox", "moveto", "lineto", "curveto", "closepath"];
    let [set_box, start, line, curve, close] = names.map(|name| {
        let mut name = Object::new(Value::Name(ps.name(name)));
        name.exec = true;
        name
    });
    let points: Vec<Segment> = path
        .iter()
        .map(|segment| {
            let place = |point: crate::matrix::Point| inverse.apply(point.x, point.y);
            match *segment {
                Segment::Move(point) => Segment::Move(place(point)),
                Segment::Line(point) => Segment::Line(place(point)),
                Segment::Curve(a, b, c) => Segment::Curve(place(a), place(b), place(c)),
                Segment::Close => Segment::Close,
            }
        })
        .collect();
    items.extend(bounds(&points).unwrap_or_default().map(Object::number));
    items.push(set_box);
    for segment in points {
        let (points, name) = match segment {
            Segment::Move(point) => (vec![point], &start),
            Segment::Line(point) => (vec![point], &line),
            Segment::Curve(a, b, c) => (vec![a, b, c], &curve),
            Segment::Close => (Vec::new(), &close),
        };
        for point in points {
            items.extend([Object::number(point.x), Object::number(point.y)]);
        }
        items.push(name.clone());
    }
    let mut path = Object::array(items);
    path.exec = true;
    ps.push(path)
}

/// Adds a path that is a procedure, or numbers and a string of numbered operators.
fn append_user_path(ps: &mut Interpreter<'_>, path: &Object) -> Res {
    let array = path.as_array().ok_or(TYPE_CHECK)?;
    let encoded = match (array.len, array.get(0), array.get(1)) {
        (2, Some(numbers), Some(codes)) => numbers.as_numbers().zip(codes.as_bytes()),
        _ => None,
    };
    let Some((numbers, codes)) = encoded else {
        // The operators keep their meaning, whatever the figure calls by their names.
        let system = ps.system.clone();
        let depth = ps.dicts.len();
        ps.dicts.push(system);
        let mut path = path.clone();
        path.exec = true;
        let result = ps.call(&path);
        ps.dicts.truncate(depth);
        return result;
    };
    const NAMES: [(&str, usize); 12] = [
        ("setbbox", 4),
        ("moveto", 2),
        ("rmoveto", 2),
        ("lineto", 2),
        ("rlineto", 2),
        ("curveto", 6),
        ("rcurveto", 6),
        ("arc", 5),
        ("arcn", 5),
        ("arct", 5),
        ("closepath", 0),
        ("ucache", 0),
    ];
    let mut numbers = numbers.into_iter();
    let mut repeat = 1;
    for code in codes {
        if code > 32 {
            repeat = code - 32;
            continue;
        }
        let (name, count) = NAMES.get(usize::from(code)).ok_or(TYPE_CHECK)?;
        let name = ps.name(name);
        let operator = ps.system.name(name).ok_or(UNDEFINED)?;
        for _ in 0..std::mem::replace(&mut repeat, 1) {
            for _ in 0..*count {
                ps.push_number(numbers.next().ok_or(TYPE_CHECK)?)?;
            }
            ps.call(&operator)?;
        }
    }
    Ok(())
}

/// Paints a path from the stack and leaves the current one alone.
fn with_user_path(
    ps: &mut Interpreter<'_>,
    paint: impl FnOnce(&mut Interpreter<'_>) -> Res,
) -> Res {
    let path = ps.pop()?;
    let outer = ps.copy_state()?;
    ps.state.new_path();
    let result = append_user_path(ps, &path).and_then(|()| paint(ps));
    ps.state = outer;
    result
}

/// The matrix that `ustroke` may have after the path.
fn pop_pen(ps: &mut Interpreter<'_>) -> Option<Matrix> {
    let numbers = ps.stack.last()?.as_numbers()?;
    let matrix = Matrix::from_slice(&numbers)?;
    ps.pop().ok()?;
    Some(matrix)
}

fn path_for_all(ps: &mut Interpreter<'_>) -> Res {
    let (close, curve) = (ps.pop_procedure()?, ps.pop_procedure()?);
    let (line, start) = (ps.pop_procedure()?, ps.pop_procedure()?);
    let inverse = ps.state.ctm.inverse().ok_or(UNDEFINED_RESULT)?;
    let path = ps.state.path.clone();
    ps.reserve(path.len())?;
    for segment in path {
        let (points, body) = match segment {
            Segment::Move(point) => (vec![point], &start),
            Segment::Line(point) => (vec![point], &line),
            Segment::Curve(a, b, c) => (vec![a, b, c], &curve),
            Segment::Close => (Vec::new(), &close),
        };
        for point in points {
            let point = inverse.apply(point.x, point.y);
            ps.push_number(point.x)?;
            ps.push_number(point.y)?;
        }
        match ps.call(body) {
            Err(Signal::Exit) => return Ok(()),
            result => result?,
        }
    }
    Ok(())
}

fn current_color(ps: &Interpreter<'_>) -> Color {
    match ps.state.paint {
        Paint::Color(color) => color,
        Paint::Pattern(_) => Color::Gray(0.0),
    }
}

fn show_at(ps: &mut Interpreter<'_>, pairs: fn(&[f64]) -> Vec<(f64, f64)>) -> Res {
    let numbers = ps.pop()?;
    let numbers = match numbers.as_numbers() {
        Some(numbers) => numbers,
        None => return Err(INVALID_ACCESS),
    };
    let text = ps.pop_bytes()?;
    let spacing = Spacing {
        advances: Some(pairs(&numbers)),
        ..Spacing::default()
    };
    ps.show(&text, &spacing, Mode::Show)
}
