//! Runs BibTeX or Biber to produce the `.bbl` files that a document asks for.
//!
//! LaTeX writes the citations to its `.aux` file (or to a `.bcf` file with `biblatex`), an external
//! program turns them into a `.bbl` file, and the next LaTeX run reads that file. The programs come
//! from the TeX installation and work on copies of the project's files in a temporary directory.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use hlx_backend::CancelToken;
use hlx_vfs::ContentHash;

use crate::asset_resolver::find_on_path;
use crate::error::TexBridgeError;

/// Name of the job in the temporary directory.
const JOB: &str = "job";
const MAX_AUX_DEPTH: usize = 16;
const TIME_LIMIT: Duration = Duration::from_secs(60);
const POLL_INTERVAL: Duration = Duration::from_millis(2);

/// Reads a file of the project or of the last LaTeX run.
pub(crate) type ReadFile<'a> = dyn FnMut(&str) -> Option<Arc<[u8]>> + 'a;

/// A problem that BibTeX or Biber reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BibliographyError {
    pub(crate) message: String,
    /// `.bib` file and 1-based line, when the program named them.
    pub(crate) location: Option<(String, u32)>,
}

/// Result for one `.bbl` file.
#[derive(Debug, Clone)]
pub(crate) enum Bibliography {
    /// The document cites nothing that can be listed, so there must be no `.bbl` file.
    Empty,
    /// Contents of the `.bbl` file.
    Generated(Arc<[u8]>),
    /// The program gave no usable output. An earlier `.bbl` file is still the best one.
    Failed,
}

/// Runs the bibliography programs, and skips runs whose input didn't change.
#[derive(Debug, Default)]
pub(crate) struct BibliographyRunner {
    /// Last run for each `.bbl` file, with a hash of its input.
    runs: BTreeMap<String, (ContentHash, Bibliography)>,
    errors: BTreeMap<String, Vec<BibliographyError>>,
}

impl BibliographyRunner {
    /// Produces the `.bbl` file called `name`.
    pub(crate) fn run(
        &mut self,
        name: &str,
        read: &mut ReadFile<'_>,
        env: &[(String, String)],
        cancel: &CancelToken,
    ) -> Result<Bibliography, TexBridgeError> {
        let Some(job) = Job::collect(name, read) else {
            self.forget(name);
            return Ok(Bibliography::Empty);
        };
        let hash = job.hash();
        if let Some((previous, bibliography)) = self.runs.get(name)
            && *previous == hash
        {
            return Ok(bibliography.clone());
        }

        self.forget(name);
        let program = job.program.name();
        let Some(binary) = find_on_path(program) else {
            let message = format!("citations need `{program}`, which is not on PATH");
            self.errors
                .insert(name.to_owned(), vec![BibliographyError::new(message)]);
            return Ok(Bibliography::Failed);
        };
        match job.execute(&binary, env, cancel) {
            Ok((bibliography, errors)) => {
                self.errors.insert(name.to_owned(), errors);
                self.runs
                    .insert(name.to_owned(), (hash, bibliography.clone()));
                Ok(bibliography)
            }
            Err(RunError::Cancelled) => Err(TexBridgeError::Cancelled),
            Err(RunError::Io(err)) => {
                let message = format!("could not run `{program}`: {err}");
                self.errors
                    .insert(name.to_owned(), vec![BibliographyError::new(message)]);
                Ok(Bibliography::Failed)
            }
        }
    }

    /// Drops what is known about the `.bbl` file called `name`.
    pub(crate) fn forget(&mut self, name: &str) {
        self.runs.remove(name);
        self.errors.remove(name);
    }

    /// Returns the problems found in the last run for each `.bbl` file.
    pub(crate) fn errors(&self) -> impl Iterator<Item = &BibliographyError> {
        self.errors.values().flatten()
    }
}

impl BibliographyError {
    const fn new(message: String) -> Self {
        Self {
            message,
            location: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Program {
    BibTex,
    Biber,
}

impl Program {
    const fn name(self) -> &'static str {
        match self {
            Self::BibTex => "bibtex",
            Self::Biber => "biber",
        }
    }
}

enum RunError {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for RunError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Everything that one run reads.
struct Job {
    program: Program,
    /// The `.aux` or `.bcf` file.
    control: Vec<u8>,
    /// Project files by name. The program looks for others in the TeX installation.
    files: BTreeMap<String, Arc<[u8]>>,
}

impl Job {
    /// Collects the input for the `.bbl` file called `name`, unless the document cites nothing.
    fn collect(name: &str, read: &mut ReadFile<'_>) -> Option<Self> {
        let stem = name.get(..name.len().checked_sub(".bbl".len())?)?;

        let mut commands = Vec::new();
        collect_aux_commands(&format!("{stem}.aux"), read, 0, &mut commands);
        let has = |command: &str| commands.iter().any(|line| line.starts_with(command));
        if has("\\bibdata{") {
            if !has("\\citation{") {
                return None;
            }
            let mut names = Vec::new();
            for line in &commands {
                if let Some(list) = argument(line, "\\bibdata{") {
                    names.extend(list.split(',').map(|item| with_extension(item, ".bib")));
                } else if let Some(style) = argument(line, "\\bibstyle{") {
                    names.push(with_extension(style, ".bst"));
                }
            }
            return Some(Self {
                program: Program::BibTex,
                control: (commands.join("\n") + "\n").into_bytes(),
                files: read_all(names, read),
            });
        }

        let control = read(&format!("{stem}.bcf"))?;
        let text = String::from_utf8_lossy(&control);
        if !text.contains("<bcf:citekey") {
            return None;
        }
        let names = text
            .split("<bcf:datasource")
            .skip(1)
            .filter_map(|rest| {
                let (_, rest) = rest.split_once('>')?;
                let (name, _) = rest.split_once('<')?;
                Some(name.trim().replace("&amp;", "&"))
            })
            .collect();
        Some(Self {
            program: Program::Biber,
            files: read_all(names, read),
            control: control.to_vec(),
        })
    }

    fn hash(&self) -> ContentHash {
        let mut input = self.program.name().as_bytes().to_vec();
        input.extend_from_slice(ContentHash::hash_bytes(&self.control).as_bytes());
        for (name, bytes) in &self.files {
            input.extend_from_slice(ContentHash::hash_bytes(name.as_bytes()).as_bytes());
            input.extend_from_slice(ContentHash::hash_bytes(bytes).as_bytes());
        }
        ContentHash::hash_bytes(&input)
    }

    fn execute(
        &self,
        binary: &Path,
        env: &[(String, String)],
        cancel: &CancelToken,
    ) -> Result<(Bibliography, Vec<BibliographyError>), RunError> {
        let dir = TempDir::create()?;
        for (name, bytes) in &self.files {
            let path = dir.path.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, bytes)?;
        }
        let control = match self.program {
            Program::BibTex => "aux",
            Program::Biber => "bcf",
        };
        fs::write(dir.path.join(JOB).with_extension(control), &self.control)?;

        let mut child = Command::new(binary)
            .arg(JOB)
            .current_dir(&dir.path)
            .envs(env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            let timed_out = started.elapsed() > TIME_LIMIT;
            if timed_out || cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if timed_out {
                    io::Error::from(io::ErrorKind::TimedOut).into()
                } else {
                    RunError::Cancelled
                });
            }
            thread::sleep(POLL_INTERVAL);
        };

        let read_output = |extension| fs::read(dir.path.join(JOB).with_extension(extension));
        let log = read_output("blg").unwrap_or_default();
        let log = String::from_utf8_lossy(&log);
        let mut errors = match self.program {
            Program::BibTex => parse_bibtex_log(&log),
            Program::Biber => parse_biber_log(&log),
        };

        // BibTeX leaves out faulty entries and lists the others. Biber stops at the first one.
        let failed = match self.program {
            Program::BibTex => status.code().is_none_or(|code| code > 2),
            Program::Biber => status.code().is_none_or(|code| code > 1),
        };
        let bibliography = match read_output("bbl") {
            Ok(bytes) if !failed => {
                if lists_entries(&bytes) {
                    Bibliography::Generated(Arc::from(bytes))
                } else {
                    Bibliography::Empty
                }
            }
            _ => Bibliography::Failed,
        };
        if matches!(bibliography, Bibliography::Failed) && errors.is_empty() {
            let message = format!("`{}` failed ({status})", self.program.name());
            errors.push(BibliographyError::new(message));
        }
        Ok((bibliography, errors))
    }
}

/// Collects the lines that BibTeX acts on from an `.aux` file and the files it includes.
fn collect_aux_commands(
    name: &str,
    read: &mut ReadFile<'_>,
    depth: usize,
    commands: &mut Vec<String>,
) {
    if depth > MAX_AUX_DEPTH {
        return;
    }
    let Some(bytes) = read(name) else {
        return;
    };
    for line in String::from_utf8_lossy(&bytes).lines() {
        if let Some(included) = argument(line, "\\@input{") {
            collect_aux_commands(included, read, depth + 1, commands);
        } else if ["\\citation{", "\\bibdata{", "\\bibstyle{"]
            .iter()
            .any(|command| line.starts_with(command))
        {
            commands.push(line.to_owned());
        }
    }
}

/// Returns the argument of `command`, which ends with an opening brace, if `line` starts with it.
fn argument<'a>(line: &'a str, command: &str) -> Option<&'a str> {
    let (argument, _) = line.strip_prefix(command)?.split_once('}')?;
    Some(argument)
}

fn with_extension(name: &str, extension: &str) -> String {
    let name = name.trim();
    if name.ends_with(extension) {
        name.to_owned()
    } else {
        format!("{name}{extension}")
    }
}

/// Reads the files that exist and whose names stay inside the temporary directory.
fn read_all(names: Vec<String>, read: &mut ReadFile<'_>) -> BTreeMap<String, Arc<[u8]>> {
    let names: BTreeSet<String> = names.into_iter().collect();
    names
        .into_iter()
        .filter(|name| {
            !name.is_empty()
                && Path::new(name)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        })
        .filter_map(|name| {
            let bytes = read(&name)?;
            Some((name, bytes))
        })
        .collect()
}

/// Whether LaTeX accepts the `.bbl` file. A `thebibliography` list without items is an error.
fn lists_entries(bbl: &[u8]) -> bool {
    let contains = |needle: &[u8]| bbl.windows(needle.len()).any(|window| window == needle);
    !contains(b"\\begin{thebibliography}") || contains(b"\\bibitem")
}

/// Reads the errors in a BibTeX log. Its warnings are about missing fields and unknown citations;
/// LaTeX reports the latter too, with their place in the source.
fn parse_bibtex_log(log: &str) -> Vec<BibliographyError> {
    let mut errors = Vec::new();
    let mut previous = "";
    for line in log.lines() {
        if let Some((message, place)) = line.split_once("---line ")
            && !line.starts_with("Warning--")
        {
            let message = if message.is_empty() {
                previous
            } else {
                message
            };
            let location = place.split_once(" of file ").and_then(|(number, file)| {
                let file = file.trim();
                (!file.ends_with(".aux")).then_some((file.to_owned(), number.parse().ok()?))
            });
            errors.push(BibliographyError {
                message: format!("BibTeX: {}", message.trim()),
                location,
            });
        }
        previous = line;
    }
    errors
}

/// Reads the errors in a Biber log.
fn parse_biber_log(log: &str) -> Vec<BibliographyError> {
    let mut errors = Vec::new();
    let mut source = None;
    for line in log.lines() {
        if let Some((_, rest)) = line.split_once("Found BibTeX data source '") {
            source = rest.strip_suffix('\'');
        }
        let Some((_, message)) = line.split_once("> ERROR - ") else {
            continue;
        };
        // Syntax errors name a temporary copy of the file: `/tmp/…/….utf8, line 2, syntax error: …`.
        let syntax_error = message
            .strip_prefix("BibTeX subsystem: ")
            .and_then(|rest| rest.split_once(", line "))
            .and_then(|(_, rest)| rest.split_once(", "));
        errors.push(match syntax_error {
            Some((number, message)) => BibliographyError {
                message: format!("Biber: {message}"),
                location: source
                    .zip(number.parse().ok())
                    .map(|(file, line)| (file.to_owned(), line)),
            },
            None => BibliographyError::new(format!("Biber: {message}")),
        });
    }
    errors
}

/// A private directory that is removed when dropped.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn create() -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;

        static COUNTER: AtomicU32 = AtomicU32::new(0);
        loop {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("hlx-bib-{}-{id}", std::process::id()));
            // Fails when the path exists, so nobody else can have prepared it.
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn collect(name: &str, files: &[(&str, &str)]) -> Option<Job> {
        Job::collect(name, &mut |wanted| {
            let (_, text) = files.iter().find(|(name, _)| *name == wanted)?;
            Some(Arc::from(text.as_bytes()))
        })
    }

    #[test]
    fn collects_citations_in_document_order_from_included_files() {
        let job = collect(
            "main.bbl",
            &[
                (
                    "main.aux",
                    "\\relax\n\\citation{a}\n\\@input{ch/one.aux}\n\\citation{c}\n\\bibstyle{own}\n\\bibdata{refs, more.bib,host,../up}\n\\newlabel{x}{{1}{1}}\n",
                ),
                ("ch/one.aux", "\\citation{b}\n"),
                ("refs.bib", "R"),
                ("more.bib", "M"),
                ("own.bst", "S"),
                ("../up.bib", "U"),
            ],
        )
        .unwrap();
        assert_eq!(job.program, Program::BibTex);
        assert_eq!(
            String::from_utf8(job.control).unwrap(),
            "\\citation{a}\n\\citation{b}\n\\citation{c}\n\\bibstyle{own}\n\\bibdata{refs, more.bib,host,../up}\n"
        );
        let names: Vec<_> = job.files.keys().map(String::as_str).collect();
        assert_eq!(names, ["more.bib", "own.bst", "refs.bib"]);
    }

    #[test]
    fn needs_a_citation() {
        let aux = "\\bibstyle{plain}\n\\bibdata{refs}\n";
        assert!(collect("main.bbl", &[("main.aux", aux)]).is_none());
        assert!(collect("main.bbl", &[("main.aux", "\\citation{a}\n")]).is_none());
        assert!(collect("main.bbl", &[]).is_none());
    }

    #[test]
    fn labels_do_not_change_the_input() {
        let aux = "\\citation{a}\n\\bibstyle{plain}\n\\bibdata{refs}\n";
        let hash = |aux: &str, bib: &str| {
            let files = [("main.aux", aux), ("refs.bib", bib)];
            collect("main.bbl", &files).unwrap().hash()
        };
        let labelled = format!("{aux}\\newlabel{{x}}{{{{1}}{{1}}}}\n");
        assert_eq!(hash(aux, "R"), hash(&labelled, "R"));
        assert_ne!(hash(aux, "R"), hash(aux, "S"));
    }

    #[test]
    fn uses_biber_for_biblatex() {
        let bcf = "<bcf:citekey order=\"1\">a</bcf:citekey><bcf:datasource type=\"file\" glob=\"false\">r&amp;d.bib</bcf:datasource>";
        let files = [("main.bcf", bcf), ("r&d.bib", "R")];
        let job = collect("main.bbl", &files).unwrap();
        assert_eq!(job.program, Program::Biber);
        assert!(job.files.contains_key("r&d.bib"));
    }

    #[test]
    fn reads_bibtex_errors() {
        let log = "\
The style file: plain.bst
I couldn't open database file nofile.bib
---line 7 of file job.aux
 : \\bibdata{refs,nofile
Database file #1: refs.bib
I was expecting a `,' or a `}'---line 2 of file refs.bib
 : @article{b, title={T}
Warning--string name \"x\" is undefined
--line 3 of file refs.bib
Warning--empty year in a
";
        assert_eq!(
            parse_bibtex_log(log),
            [
                BibliographyError::new("BibTeX: I couldn't open database file nofile.bib".into()),
                BibliographyError {
                    message: "BibTeX: I was expecting a `,' or a `}'".into(),
                    location: Some(("refs.bib".into(), 2)),
                },
            ]
        );
    }

    #[test]
    fn reads_biber_errors_without_temporary_paths() {
        let log = "\
[101] bibtex.pm:1519> INFO - Found BibTeX data source 'refs.bib'
[104] Utils.pm:399> ERROR - BibTeX subsystem: /tmp/biber_tmp_ixvm/8fe4_14195.utf8, line 2, syntax error: found \"author\"
[104] Biber.pm:131> WARN - Duplicate entry key: 'a' in file 'refs.bib', skipping ...
[104] Utils.pm:399> ERROR - Cannot find 'nofile.bib'!
";
        assert_eq!(
            parse_biber_log(log),
            [
                BibliographyError {
                    message: "Biber: syntax error: found \"author\"".into(),
                    location: Some(("refs.bib".into(), 2)),
                },
                BibliographyError::new("Biber: Cannot find 'nofile.bib'!".into()),
            ]
        );
    }

    /// Runs `script` in place of BibTeX for a document that cites `a` from `refs.bib`.
    fn execute(script: &str, cancel: &CancelToken) -> (Bibliography, Vec<BibliographyError>) {
        let aux = "\\citation{a}\n\\bibstyle{plain}\n\\bibdata{sub/refs}\n";
        let files = [("main.aux", aux), ("sub/refs.bib", "R")];
        let mut job = collect("main.bbl", &files).unwrap();
        // `sh job` reads its commands from the file `job`.
        job.files
            .insert(JOB.to_owned(), Arc::from(script.as_bytes()));
        match job.execute(Path::new("/bin/sh"), &[], cancel) {
            Ok(result) => result,
            Err(RunError::Io(err)) => panic!("{err}"),
            Err(RunError::Cancelled) => (Bibliography::Empty, Vec::new()),
        }
    }

    #[test]
    fn runs_the_program_on_copies_of_the_files() {
        let cancel = CancelToken::new();
        let (bibliography, errors) = execute("cat job.aux sub/refs.bib > job.bbl; exit 1", &cancel);
        let Bibliography::Generated(bytes) = bibliography else {
            panic!("{bibliography:?}");
        };
        assert!(bytes.starts_with(b"\\citation{a}") && bytes.ends_with(b"R"));
        assert!(errors.is_empty(), "{errors:?}");
    }

    #[test]
    fn reports_a_program_that_gives_no_output() {
        let (bibliography, errors) = execute("exit 3", &CancelToken::new());
        assert!(matches!(bibliography, Bibliography::Failed));
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn stops_a_cancelled_program() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let started = Instant::now();
        execute("exec sleep 30", &cancel);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn rejects_lists_without_items() {
        assert!(!lists_entries(
            b"\\begin{thebibliography}{}\n\\end{thebibliography}"
        ));
        assert!(lists_entries(
            b"\\begin{thebibliography}{1}\n\\bibitem{a}\n\\end{thebibliography}"
        ));
        assert!(lists_entries(b"\\refsection{0}"));
    }
}
