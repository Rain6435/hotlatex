//! Calls of `pygmentize`, and the Python code of `minted` that shifts listings to the left.

use serde_json::{Map, Value, json};

use crate::plain::{self, Options};
use crate::{Files, Outcome, RESULTS};

/// Options that have a value.
const WITH_VALUE: &str = "lFfOPoSaNH";
/// Options without one.
const FLAGS: &str = "gxvs";

/// What a call asks for.
#[derive(Debug, Default)]
struct Call {
    /// All of them. The name of the output file decides about its encoding and format, too.
    arguments: Vec<String>,
    /// Pairs of an option and its value.
    options: Vec<(char, String)>,
    input: Option<String>,
    output: Option<String>,
}

impl Call {
    /// Returns `None` if there is something that `pygmentize` reads in another way.
    fn parse(words: &[String]) -> Option<Self> {
        let mut call = Self::default();
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let mut letters = word.chars();
            if letters.next() != Some('-') || word == "-" {
                if call.input.replace(word.clone()).is_some() {
                    return None;
                }
                call.arguments.push(word.clone());
                continue;
            }
            let letter = letters.next()?;
            let attached = letters.as_str();
            if FLAGS.contains(letter) && attached.is_empty() {
                call.arguments.push(word.clone());
                continue;
            }
            if !WITH_VALUE.contains(letter) {
                return None;
            }
            let value = if attached.is_empty() {
                words.next()?
            } else {
                attached
            };
            if letter == 'o' {
                call.output = Some(value.to_owned());
            }
            call.arguments
                .extend([format!("-{letter}"), value.to_owned()]);
            call.options.push((letter, value.to_owned()));
        }
        Some(call)
    }

    fn last(&self, letter: char) -> Option<&str> {
        let mut found = self.options.iter().rev();
        let (_, value) = found.find(|(option, _)| *option == letter)?;
        Some(value)
    }

    /// Settings of `-P` and `-O`, in their order.
    fn settings(&self) -> impl Iterator<Item = (&str, &str)> {
        self.options
            .iter()
            .flat_map(|(letter, value)| match letter {
                'P' => vec![value.as_str()],
                'O' => value.split(',').collect(),
                _ => Vec::new(),
            })
            .map(|setting| setting.split_once('=').unwrap_or((setting, "true")))
            .map(|(name, value)| (name.trim(), value))
    }

    fn plain_options(&self) -> Options {
        let mut options = Options {
            prefix: "PY".to_owned(),
            ..Options::default()
        };
        for (name, value) in self.settings() {
            let is_on = matches!(
                value.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
            match name {
                "commandprefix" => value.clone_into(&mut options.prefix),
                "verboptions" => value.clone_into(&mut options.verbatim),
                "stripnl" => options.keeps_blank_lines = !is_on,
                "stripall" => options.strips_all = is_on,
                "mathescape" | "texcomments" | "texcl" => options.has_math |= is_on,
                "escapeinside" => {
                    let mut letters = value.chars();
                    options.escape = match (letters.next(), letters.next(), letters.next()) {
                        (Some(open), Some(close), None) => Some((open, close)),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        for (letter, value) in &self.options {
            if *letter == 'F'
                && let Some(settings) = value.strip_prefix("gobble:")
                && let Some(count) = settings
                    .split(',')
                    .find_map(|setting| setting.trim().strip_prefix("n="))
            {
                options.gobble = count.trim().parse().unwrap_or(0);
            }
        }
        options
    }
}

/// Answers a call of `pygmentize` with its result, or with code without colours.
pub(crate) fn run<F: Files>(words: &[String], files: &mut F) -> Result<Option<Outcome>, F::Error> {
    let Some(call) = Call::parse(words) else {
        return Ok(None);
    };
    let mut contents = Map::new();
    let mut code = None;
    if let Some(name) = &call.input {
        let Some(bytes) = files.read(name)? else {
            return Ok(Some(Outcome::new(1)));
        };
        contents.insert(name.clone(), as_text(&bytes));
        code = Some(bytes);
    }
    // Languages that the project defines itself: `-x -l lexer.py:Name`.
    if call.arguments.iter().any(|word| word == "-x")
        && let Some(name) = call.last('l')
    {
        let name = name.split(':').next().unwrap_or_default();
        if let Some(bytes) = files.read(name)? {
            contents.insert(name.to_owned(), as_text(&bytes));
        }
    }

    let job = json!({ "arguments": &call.arguments, "files": contents }).to_string();
    let hash = blake3::hash(job.as_bytes()).to_hex();
    let result = format!("{RESULTS}{}", &hash.as_str()[..32]);
    let mut outcome = match files.read(&result)? {
        Some(contents) => finished(&contents),
        None => {
            files.request(&result, &job)?;
            let is_latex = match (call.last('f'), &call.output) {
                (Some(format), _) => matches!(format, "latex" | "tex"),
                (None, Some(name)) => name.ends_with(".tex"),
                (None, None) => false,
            };
            let output = match (code, call.last('S')) {
                _ if !is_latex => Vec::new(),
                (_, Some(_)) => plain::style(&call.plain_options().prefix).into_bytes(),
                (Some(code), None) => plain::listing(&code, &call.plain_options()),
                (None, None) => Vec::new(),
            };
            Outcome { status: 0, output }
        }
    };
    if let Some(name) = &call.output
        && outcome.status == 0
    {
        files.write(name, &outcome.output)?;
        outcome.output.clear();
    }
    Ok(Some(outcome))
}

fn finished(result: &[u8]) -> Outcome {
    match result.strip_prefix(b"0\n") {
        Some(output) => Outcome {
            status: 0,
            output: output.to_vec(),
        },
        None => Outcome::new(1),
    }
}

/// JSON has no bytes, so each becomes a character.
fn as_text(bytes: &[u8]) -> Value {
    Value::String(bytes.iter().copied().map(char::from).collect())
}

/// Carries out the Python program with which `minted` removes the spaces that all lines of a listing
/// have in common. `file` is its argument.
pub(crate) fn autogobble<F: Files>(
    code: &str,
    file: Option<&String>,
    files: &mut F,
) -> Result<Option<Outcome>, F::Error> {
    let is_known = code.contains("textwrap.dedent(") && code.contains("fvstartnum");
    let mut names = code
        .split("os.path.expandvars(\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next());
    let input = match file {
        Some(file) => Some(file.as_str()),
        None => names.next(),
    };
    let (true, Some(input), Some(output)) = (is_known, input, names.next()) else {
        return Ok(None);
    };
    let Some(contents) = files.read(&unescaped(input))? else {
        files.remove(&unescaped(output))?;
        return Ok(Some(Outcome::new(0)));
    };
    let first = number(code, "fvstartnum = ").max(1) - 1;
    let last = number(code, "fvstopnum = ");
    let lines: Vec<&[u8]> = contents.split_inclusive(|byte| *byte == b'\n').collect();
    let start = first.min(lines.len());
    let end = if last > 0 {
        last.clamp(start, lines.len().max(start))
    } else {
        lines.len()
    };
    let mut text = Vec::with_capacity(contents.len());
    for part in [&lines[..start], &lines[start..end], &lines[end..]] {
        dedent(part, &mut text);
    }
    files.write(&unescaped(output), &text)?;
    Ok(Some(Outcome::new(0)))
}

/// Reads the number behind `name`, which is 0 if it is negative or missing.
fn number(code: &str, name: &str) -> usize {
    let rest = code.split_once(name).map_or("", |(_, rest)| rest);
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().unwrap_or(0)
}

/// Undoes the doubled backslashes of Python.
fn unescaped(text: &str) -> String {
    text.replace("\\\\", "\\")
}

/// Works like Python's `textwrap.dedent`.
fn dedent(lines: &[&[u8]], text: &mut Vec<u8>) {
    let is_space = |byte: &u8| matches!(byte, b' ' | b'\t');
    let indent = |line: &[u8]| line.iter().take_while(|byte| is_space(byte)).count();
    let is_blank = |line: &[u8]| {
        line.get(indent(line)..)
            .is_none_or(|rest| rest.is_empty() || rest == b"\n" || rest == b"\r\n")
    };
    let mut margin: Option<&[u8]> = None;
    for line in lines.iter().filter(|line| !is_blank(line)) {
        let own = &line[..indent(line)];
        margin = Some(margin.map_or(own, |margin| {
            let common = margin.iter().zip(own).take_while(|(a, b)| a == b).count();
            &margin[..common]
        }));
    }
    let margin = margin.map_or(0, <[u8]>::len);
    for line in lines {
        if is_blank(line) {
            text.extend(
                line.iter()
                    .skip(indent(line))
                    .filter(|byte| **byte != b'\r'),
            );
        } else {
            text.extend_from_slice(&line[margin..]);
        }
    }
}
