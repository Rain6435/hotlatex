//! Answers the commands that LaTeX documents give to the system with `\write18`.
//!
//! No program ever starts. A few commands that packages such as `minted` need are carried out here on
//! the files of the document, and all others fail as if there were no such program.
//!
//! Pygments, which `minted` calls to highlight code, takes too long to wait for it. Its result comes
//! from a file that an earlier run left ([`RESULTS`]). If there is none, the call is noted for a run
//! after the pass of TeX, and the code has no colours until the next pass.

#![forbid(unsafe_code)]

mod latexminted;
mod plain;
mod pygmentize;
mod words;

use std::fmt::Write as _;

use words::{Simple, Word};

/// Folder in the project for results of Pygments.
pub const RESULTS: &str = ".hlx-pygments/";

/// Files as the program sees them that gives a command.
pub trait Files {
    type Error;

    /// Returns the contents of a file, or `None` if there is no such file.
    fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>, Self::Error>;

    fn write(&mut self, path: &str, contents: &[u8]) -> Result<(), Self::Error>;

    /// Removes a file that the program wrote.
    fn remove(&mut self, path: &str) -> Result<(), Self::Error>;

    /// Notes that the file `result` is missing, which Pygments writes when it is given `job`.
    fn request(&mut self, result: &str, job: &str) -> Result<(), Self::Error>;
}

/// Carries out a command line, and returns its exit status, or `None` for a command that is not
/// supported.
pub fn run<F: Files>(command: &str, files: &mut F) -> Result<Option<i32>, F::Error> {
    let Some(commands) = words::parse(command) else {
        return Ok(None);
    };
    let mut status = 0;
    for Simple {
        words,
        target,
        needs_success,
    } in commands
    {
        if needs_success && status != 0 {
            continue;
        }
        let mut arguments = Vec::new();
        for word in words {
            match word {
                Word::Text(text) => arguments.push(text),
                Word::Found(names) => arguments.extend(find(&names, files)?),
            }
        }
        let Some(result) = run_simple(&arguments, files)? else {
            return Ok(None);
        };
        status = result.status;
        // Other output would show on the terminal.
        if let Some(target) = target.filter(|target| target != "/dev/null") {
            files.write(&target, &result.output)?;
        }
    }
    Ok(Some(status))
}

/// Input for a run of Pygments with the jobs of [`Files::request`], by their results.
pub fn batch<'a>(jobs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut text = String::from("{");
    for (index, (result, job)) in jobs.into_iter().enumerate() {
        let comma = if index == 0 { "" } else { "," };
        // Writing to a string cannot fail.
        let _ = write!(text, "{comma}{}:{job}", serde_json::Value::from(result));
    }
    text.push('}');
    text
}

/// Result for a job that Pygments did not finish.
#[must_use]
pub fn failure(reason: &str) -> Vec<u8> {
    format!("1\n{reason}").into_bytes()
}

/// Returns what went wrong if the file `result` in [`RESULTS`] says so.
#[must_use]
pub fn warning(result: &[u8]) -> Option<String> {
    let message = result.strip_prefix(b"1\n")?;
    let message = String::from_utf8_lossy(message);
    let line = message.lines().next().unwrap_or_default();
    let line = line.trim_start_matches("Error: ").trim_end_matches('.');
    let line = if line.is_empty() {
        "it gave no reason"
    } else {
        line
    };
    Some(format!("Pygments: {line}"))
}

/// Outcome of a command, with what it writes to its standard output.
struct Outcome {
    status: i32,
    output: Vec<u8>,
}

impl Outcome {
    const fn new(status: i32) -> Self {
        Self {
            status,
            output: Vec::new(),
        }
    }
}

const PYTHONS: [&str; 2] = ["python3", "python"];

fn run_simple<F: Files>(words: &[String], files: &mut F) -> Result<Option<Outcome>, F::Error> {
    let Some((program, arguments)) = words.split_first() else {
        return Ok(None);
    };
    let program = program.rsplit('/').next().unwrap_or_default();
    // Options of `mkdir`, `rm` and `mv` make no difference here.
    let names = || {
        arguments
            .iter()
            .filter(|word| !word.starts_with('-'))
            .map(String::as_str)
    };
    let outcome = match program {
        "pygmentize" => return pygmentize::run(arguments, files),
        "latexminted" => return latexminted::run(arguments, files),
        "mkdir" => Outcome::new(0),
        "command" | "which" => {
            let is_known = |name: &str| {
                let name = name.rsplit('/').next().unwrap_or_default();
                matches!(name, "pygmentize" | "latexminted") || PYTHONS.contains(&name)
            };
            Outcome::new(i32::from(!names().all(is_known)))
        }
        "touch" => {
            for name in names() {
                if files.read(name)?.is_none() {
                    files.write(name, b"")?;
                }
            }
            Outcome::new(0)
        }
        "rm" => {
            for name in names() {
                files.remove(name)?;
            }
            Outcome::new(0)
        }
        "mv" | "cp" => {
            let names: Vec<&str> = names().collect();
            let [from, to] = names[..] else {
                return Ok(None);
            };
            let Some(contents) = files.read(from)? else {
                return Ok(Some(Outcome::new(1)));
            };
            let to = if to.ends_with('/') {
                &format!("{to}{}", from.rsplit('/').next().unwrap_or_default())
            } else {
                to
            };
            files.write(to, &contents)?;
            if program == "mv" {
                files.remove(from)?;
            }
            Outcome::new(0)
        }
        "kpsewhich" => match arguments {
            [name] if name == "-var-value=max_print_line" => Outcome {
                status: 0,
                output: b"79\n".to_vec(),
            },
            [name] if !name.starts_with('-') && files.read(name)?.is_some() => Outcome {
                status: 0,
                output: format!("{name}\n").into_bytes(),
            },
            _ => Outcome::new(1),
        },
        "uname" => Outcome {
            status: 0,
            output: b"Linux\n".to_vec(),
        },
        _ if PYTHONS.contains(&program) => match arguments {
            [option, code, ..] if option == "-c" => {
                return pygmentize::autogobble(code, arguments.get(2), files);
            }
            _ => return Ok(None),
        },
        _ => return Ok(None),
    };
    Ok(Some(outcome))
}

/// Finds the file that `kpsewhich` would name, or else the last of `names`.
fn find<F: Files>(names: &[String], files: &mut F) -> Result<Option<String>, F::Error> {
    for name in names {
        if files.read(name)?.is_some() {
            return Ok(Some(name.clone()));
        }
    }
    Ok(names.last().cloned())
}

#[cfg(test)]
mod tests;
