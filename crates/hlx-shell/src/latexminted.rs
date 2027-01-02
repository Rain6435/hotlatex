//! Calls of `latexminted`, the helper program of `minted` 3.
//!
//! No program ever starts. Configuration and cleanup commands are answered directly on the files
//! of the document. Highlighting, style definitions, and batch jobs come from a file left by an
//! earlier Pygments run ([`RESULTS`]), or fall back to plain output until the next pass.

use serde_json::{Map, Value, json};

use crate::plain::{self, Options};
use crate::{Files, Outcome, RESULTS};

/// Version reported to `minted` 3.
const VERSION: &str = "0.5.0";

/// Subcommands supported by `latexminted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subcommand {
    Config,
    Batch,
    Highlight,
    Styledef,
    Clean,
    CleanConfig,
    CleanTemp,
}

impl Subcommand {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "config" => Some(Self::Config),
            "batch" => Some(Self::Batch),
            "highlight" => Some(Self::Highlight),
            "styledef" => Some(Self::Styledef),
            "clean" => Some(Self::Clean),
            "cleanconfig" => Some(Self::CleanConfig),
            "cleantemp" => Some(Self::CleanTemp),
            _ => None,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Batch => "batch",
            Self::Highlight => "highlight",
            Self::Styledef => "styledef",
            Self::Clean => "clean",
            Self::CleanConfig => "cleanconfig",
            Self::CleanTemp => "cleantemp",
        }
    }
}

/// Parsed `latexminted` invocation.
#[derive(Debug, PartialEq, Eq)]
enum Call {
    Version,
    Command {
        subcommand: Subcommand,
        timestamp: Option<String>,
        debug: bool,
        minted_version: Option<String>,
        hash: String,
    },
}

impl Call {
    fn parse(words: &[String]) -> Option<Self> {
        match words {
            [flag] if flag == "--version" || flag == "-V" => return Some(Self::Version),
            _ => {}
        }
        let (first, rest) = words.split_first()?;
        let subcommand = Subcommand::parse(first)?;
        let mut timestamp = None;
        let mut debug = false;
        let mut minted_version = None;
        let mut hash = None;
        let mut iter = rest.iter();
        while let Some(word) = iter.next() {
            if word == "--debug" {
                debug = true;
            } else if word == "--timestamp" {
                timestamp = Some(iter.next()?.clone());
            } else if let Some(value) = word.strip_prefix("--timestamp=") {
                timestamp = Some(value.to_owned());
            } else if word == "--minted-version" {
                minted_version = Some(iter.next()?.clone());
            } else if let Some(value) = word.strip_prefix("--minted-version=") {
                minted_version = Some(value.to_owned());
            } else if word.starts_with('-') {
                return None;
            } else {
                if !is_safe_id(word) || hash.replace(word.clone()).is_some() {
                    return None;
                }
            }
        }
        let hash = hash?;
        Some(Self::Command {
            subcommand,
            timestamp,
            debug,
            minted_version,
            hash,
        })
    }
}

/// Checks that a `latexminted` hash/identifier cannot traverse directories or inject syntax.
fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Answers a call of `latexminted`.
pub(crate) fn run<F: Files>(words: &[String], files: &mut F) -> Result<Option<Outcome>, F::Error> {
    let Some(call) = Call::parse(words) else {
        return Ok(None);
    };
    let (subcommand, timestamp, debug, minted_version, hash) = match call {
        Call::Version => {
            return Ok(Some(Outcome {
                status: 0,
                output: format!(
                    "latexminted {VERSION} Python executable for the LaTeX minted package\n"
                )
                .into_bytes(),
            }));
        }
        Call::Command {
            subcommand,
            timestamp,
            debug,
            minted_version,
            hash,
        } => (subcommand, timestamp, debug, minted_version, hash),
    };

    let data_path = format!("_{hash}.data.minted");
    let config_path = format!("_{hash}.config.minted");

    match subcommand {
        Subcommand::Config => {
            let data = files.read(&data_path)?;
            let data_text = data
                .as_deref()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default();
            let ts = timestamp
                .or_else(|| extract_field(&data_text, "timestamp"))
                .unwrap_or_default();
            let cachepath = extract_field(&data_text, "cachedir").unwrap_or_default();
            let config = format!(
                "\\xdef\\minted@executable@version{{\\detokenize{{{VERSION}}}}}%\n\
                 \\xdef\\minted@executable@timestamp{{\\detokenize{{{ts}}}}}%\n\
                 \\xdef\\minted@config@timestamp{{\\detokenize{{{ts}}}}}%\n\
                 \\xdef\\minted@config@cachepath{{\\detokenize{{{cachepath}}}}}%\n"
            );
            files.write(&config_path, config.as_bytes())?;
            Ok(Some(Outcome::new(0)))
        }
        Subcommand::CleanConfig => {
            files.remove(&config_path)?;
            files.remove(&data_path)?;
            Ok(Some(Outcome::new(0)))
        }
        Subcommand::CleanTemp => {
            files.remove(&data_path)?;
            Ok(Some(Outcome::new(0)))
        }
        Subcommand::Clean => {
            files.remove(&config_path)?;
            files.remove(&data_path)?;
            Ok(Some(Outcome::new(0)))
        }
        Subcommand::Batch | Subcommand::Highlight | Subcommand::Styledef => {
            let Some(data_bytes) = files.read(&data_path)? else {
                return Ok(Some(Outcome::new(1)));
            };
            let data_text = String::from_utf8_lossy(&data_bytes).into_owned();
            let mut contents = Map::new();
            contents.insert(data_path.clone(), as_text(&data_bytes));

            if let Some(input_file) = extract_field(&data_text, "filename")
                && let Some(bytes) = files.read(&input_file)?
            {
                contents.insert(input_file, as_text(&bytes));
            }

            let job = json!({
                "kind": "latexminted",
                "command": subcommand.as_str(),
                "hash": &hash,
                "timestamp": timestamp.unwrap_or_default(),
                "debug": debug,
                "minted_version": minted_version.unwrap_or_default(),
                "data": &data_text,
                "files": contents,
            })
            .to_string();

            let digest = blake3::hash(job.as_bytes()).to_hex();
            let result_path = format!("{RESULTS}{}", &digest.as_str()[..32]);

            match files.read(&result_path)? {
                Some(result_bytes) => {
                    let Some(payload) = result_bytes.strip_prefix(b"0\n") else {
                        return Ok(Some(Outcome::new(1)));
                    };
                    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(payload) {
                        for (path, value) in map {
                            if let Some(text) = value.as_str() {
                                files.write(&path, text.as_bytes())?;
                            }
                        }
                        return Ok(Some(Outcome::new(0)));
                    }
                    Ok(Some(Outcome {
                        status: 0,
                        output: payload.to_vec(),
                    }))
                }
                None => {
                    files.request(&result_path, &job)?;
                    write_fallback(subcommand, &data_text, files)?;
                    Ok(Some(Outcome::new(0)))
                }
            }
        }
    }
}

/// Writes a plain (uncoloured) fallback file while Pygments has not yet run.
fn write_fallback<F: Files>(
    subcommand: Subcommand,
    data_text: &str,
    files: &mut F,
) -> Result<(), F::Error> {
    let prefix = extract_field(data_text, "commandprefix").unwrap_or_else(|| String::from("PYG"));
    match subcommand {
        Subcommand::Styledef => {
            if let Some(out) = extract_field(data_text, "output") {
                files.write(&out, plain::style(&prefix).as_bytes())?;
            }
        }
        Subcommand::Highlight => {
            if let Some(out) = extract_field(data_text, "output") {
                let code = if let Some(input) = extract_field(data_text, "filename") {
                    files.read(&input)?.unwrap_or_default()
                } else {
                    extract_field(data_text, "code")
                        .map(String::into_bytes)
                        .unwrap_or_default()
                };
                let options = Options {
                    prefix,
                    ..Options::default()
                };
                files.write(&out, &plain::listing(&code, &options))?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// JSON has no bytes, so each becomes a character.
fn as_text(bytes: &[u8]) -> Value {
    Value::String(bytes.iter().copied().map(char::from).collect())
}

/// Extracts a string field from either JSON or `latex2pydata`-style key/value data.
fn extract_field(text: &str, key: &str) -> Option<String> {
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text)
        && let Some(value) = map.get(key)
    {
        return match value {
            Value::String(s) => Some(s.clone()),
            _ => None,
        };
    }
    // Simple scan for `"key": "value"` or `"key" = "value"` without external dependencies.
    let needle = format!("\"{key}\"");
    let (_, rest) = text.split_once(&needle)?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('='))?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(value),
            '\\' => {
                let escaped = chars.next()?;
                match escaped {
                    'n' => value.push('\n'),
                    'r' => value.push('\r'),
                    't' => value.push('\t'),
                    other => value.push(other),
                }
            }
            other => value.push(other),
        }
    }
    None
}
