//! Finds the calls of MakeIndex that a document needs.

use std::collections::BTreeSet;

use crate::{Job, Plan};

/// A finished run of LaTeX.
#[derive(Debug, Clone, Copy)]
pub struct Pass<'a> {
    /// Name of the main file without its extension.
    pub job_name: &'a str,
    pub log: &'a str,
    /// Files that the run wrote.
    pub written: &'a [&'a str],
    /// Files of the project that the run read.
    pub read: &'a [&'a str],
}

/// Finds the calls of MakeIndex that are due after `pass`. `contents` returns the current contents of
/// a file of the project.
///
/// Files without entries need no call, since MakeIndex refuses them.
pub fn plan<E>(
    pass: &Pass<'_>,
    mut contents: impl FnMut(&str) -> Result<Option<Vec<u8>>, E>,
) -> Result<Plan, E> {
    let mut text = |path: &str| -> Result<String, E> {
        let bytes = contents(path)?.unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let mut plan = Plan::default();
    glossaries(pass, &mut text, &mut plan)?;
    commands(pass.log, &mut plan);
    known_packages(pass, &mut text, &mut plan)?;

    let written: BTreeSet<&str> = pass.written.iter().copied().collect();
    let mut jobs: Vec<Job> = Vec::new();
    for job in plan.jobs {
        let is_known = jobs
            .iter()
            .any(|known| known.output == job.output || known.input == job.input);
        if is_known || !written.contains(job.input.as_str()) {
            continue;
        }
        let entries = text(&job.input)?;
        if entries.trim().is_empty() {
            continue;
        }
        // The packages `splitidx` and `imakeidx` can write several indexes into one file.
        if entries
            .lines()
            .any(|line| line.starts_with("\\indexentry["))
        {
            plan.warnings.push(format!(
                "The indexes in `{}' cannot be sorted, because the program splitindex is not \
                 supported; let the package write one file for each index",
                job.input
            ));
            continue;
        }
        jobs.push(job);
    }
    plan.jobs = jobs;
    Ok(plan)
}

/// Adds the glossaries of the package `glossaries`, which describes them in the `.aux` file.
fn glossaries<E>(
    pass: &Pass<'_>,
    text: &mut impl FnMut(&str) -> Result<String, E>,
    plan: &mut Plan,
) -> Result<(), E> {
    let mut style = None;
    let mut letter_order = false;
    let mut types = Vec::new();
    let mut needs_bib2gls = false;

    let mut waiting = vec![format!("{}.aux", pass.job_name)];
    let mut visited = BTreeSet::new();
    while let Some(path) = waiting.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        for line in text(&path)?.lines() {
            let Some((command, rest)) = line.split_once('{') else {
                continue;
            };
            let mut values = rest.split(['{', '}']).step_by(2);
            // Names with spaces are in quotes.
            let first = values.next().unwrap_or_default().replace('"', "");
            match command {
                "\\@input" => waiting.push(first),
                "\\@istfilename" => style = Some(first),
                "\\@glsorder" => letter_order = first == "letter",
                "\\glsxtr@resource" => needs_bib2gls = true,
                "\\@newglossary" => {
                    if let (Some(transcript), Some(output), Some(input)) =
                        (values.next(), values.next(), values.next())
                    {
                        types.push([transcript, output, input].map(str::to_owned));
                    }
                }
                _ => {}
            }
        }
    }

    if needs_bib2gls {
        plan.warnings.push(
            "The glossaries cannot be made, because the program bib2gls is not supported"
                .to_owned(),
        );
    }
    let Some(style) = style else {
        return Ok(());
    };
    let uses_xindy = style.ends_with(".xdy");
    for extensions in types {
        let [transcript, output, input] =
            extensions.map(|extension| format!("{}.{extension}", pass.job_name));
        if uses_xindy {
            if pass.written.contains(&input.as_str()) && !text(&input)?.trim().is_empty() {
                plan.warnings.push(format!(
                    "The glossary in `{input}' cannot be sorted, because the program xindy is not \
                     supported; load the package glossaries without the option xindy"
                ));
            }
            continue;
        }
        let mut arguments: Vec<String> = Vec::new();
        if letter_order {
            arguments.push("-l".to_owned());
        }
        arguments
            .extend(["-s", &style, "-t", &transcript, "-o", &output, &input].map(str::to_owned));
        plan.jobs.push(Job {
            arguments,
            input,
            output,
            transcript,
            is_glossary: true,
        });
    }
    Ok(())
}

/// Adds the commands that packages such as `imakeidx` run, or ask the user to run, going by the log.
fn commands(log: &str, plan: &mut Plan) {
    const RUN: &str = "runsystem(";
    const REQUEST: &str = "again after calling";
    let mut lines = log.lines();
    while let Some(line) = lines.next() {
        let command = if let Some((_, rest)) = line.split_once(RUN) {
            rest.rsplit_once(")...").map(|(command, _)| command)
        } else if line.ends_with(REQUEST) {
            // (imakeidx)                `makeindex -s main.ist main.idx' on input line 7.
            lines
                .next()
                .and_then(|line| line.split_once('`'))
                .and_then(|(_, rest)| rest.split_once('\''))
                .map(|(command, _)| command)
        } else {
            None
        };
        let Some(command) = command else {
            continue;
        };
        let words = words(command);
        match words.first().map(String::as_str) {
            Some("makeindex") => plan.jobs.extend(job_of_command(&words[1..])),
            Some(program @ ("xindy" | "texindy" | "truexindy")) => {
                let warning = format!(
                    "The index is sorted by MakeIndex, because the program {program} is not \
                     supported"
                );
                if !plan.warnings.contains(&warning) {
                    plan.warnings.push(warning);
                }
            }
            _ => {}
        }
    }
}

/// Splits a command at spaces outside of quotes.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut is_open = false;
    let mut quote = None;
    for character in command.chars() {
        if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '"' | '\'') {
            quote = Some(character);
            is_open = true;
        } else if quote.is_none() && character.is_whitespace() {
            if std::mem::take(&mut is_open) {
                words.push(std::mem::take(&mut word));
            }
        } else {
            word.push(character);
            is_open = true;
        }
    }
    if is_open {
        words.push(word);
    }
    words
}

/// Reads the arguments as MakeIndex does. Returns `None` if they name no input file, or several.
fn job_of_command(arguments: &[String]) -> Option<Job> {
    let mut input = None;
    let mut output = None;
    let mut transcript = None;
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let Some(options) = word.strip_prefix('-') else {
            if input.replace(word).is_some() {
                return None;
            }
            continue;
        };
        for option in options.chars() {
            match option {
                'o' => output = words.next(),
                't' => transcript = words.next(),
                's' | 'p' => {
                    words.next();
                }
                // Reads from the terminal.
                'i' => return None,
                _ => {}
            }
        }
    }
    let input = input?;
    let has_extension = input.rsplit('/').next()?.contains('.');
    let input = if has_extension {
        input.clone()
    } else {
        format!("{input}.idx")
    };
    let of = |extension| with_extension(&input, extension);
    Some(Job {
        arguments: arguments.to_vec(),
        output: output.cloned().unwrap_or_else(|| of("ind")),
        transcript: transcript.cloned().unwrap_or_else(|| of("ilg")),
        input,
        is_glossary: false,
    })
}

fn with_extension(path: &str, extension: &str) -> String {
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    format!("{stem}.{extension}")
}

/// Adds the calls that the documentation of packages tells their users to make.
fn known_packages<E>(
    pass: &Pass<'_>,
    text: &mut impl FnMut(&str) -> Result<String, E>,
    plan: &mut Plan,
) -> Result<(), E> {
    let has_loaded = |file: &str| pass.log.contains(&format!("/{file}"));
    let has_doc = has_loaded("doc.sty");
    let main_index = format!("{}.idx", pass.job_name);
    let mut add = |input: &str, output: &str, style: Option<&str>| {
        let output = with_extension(input, output);
        let transcript = with_extension(input, "ilg");
        let mut arguments = Vec::new();
        if let Some(style) = style {
            arguments.extend(["-s", style].map(str::to_owned));
        }
        arguments.extend(["-t", &transcript, "-o", &output, input].map(str::to_owned));
        plan.jobs.push(Job {
            arguments,
            input: input.to_owned(),
            output,
            transcript,
            is_glossary: false,
        });
    };

    for path in pass.written {
        match path.rsplit_once('.') {
            Some((_, "idx")) => {
                add(
                    path,
                    "ind",
                    (has_doc && *path == main_index).then_some("gind.ist"),
                );
            }
            Some((_, "glo")) if has_doc => add(path, "gls", Some("gglo.ist")),
            Some((_, "nlo")) => {
                let style = if has_loaded("nomentbl.sty") {
                    "nomentbl.ist"
                } else {
                    "nomencl.ist"
                };
                add(path, "nls", Some(style));
            }
            _ => {}
        }
    }
    // The package `index` lets documents choose the extensions: \newindex{aut}{adx}{and}{Authors}
    if has_loaded("index.sty") {
        for path in pass.read {
            if !["tex", "sty", "cls"]
                .iter()
                .any(|kind| path.ends_with(kind))
            {
                continue;
            }
            let source = text(path)?;
            for (input, output) in declared_indexes(&source) {
                add(&format!("{}.{input}", pass.job_name), output, None);
            }
        }
    }
    Ok(())
}

/// Extensions in commands such as `\newindex[thesection]{aut}{adx}{and}{Authors}`.
fn declared_indexes(source: &str) -> impl Iterator<Item = (&str, &str)> {
    // `\renewindex` is matched here as well.
    source
        .match_indices("newindex")
        .filter_map(|(at, command)| {
            let rest = &source[at + command.len()..];
            let rest = rest.strip_prefix('*').unwrap_or(rest).trim_start();
            let rest = match rest.strip_prefix('[') {
                Some(option) => option.split_once(']')?.1.trim_start(),
                None => rest,
            };
            let mut values = rest.strip_prefix('{')?.split('}').skip(1);
            let mut value = || values.next()?.trim_start().strip_prefix('{');
            Some((value()?, value()?))
        })
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    /// Plans for a document `main` that wrote `files`.
    fn plan_of(log: &str, files: &[(&str, &str)]) -> Plan {
        let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
        let pass = Pass {
            job_name: "main",
            log,
            written: &names,
            read: &names,
        };
        let contents = |path: &str| {
            let file = files.iter().find(|(name, _)| *name == path);
            Ok::<_, Infallible>(file.map(|(_, text)| text.as_bytes().to_vec()))
        };
        plan(&pass, contents).unwrap()
    }

    fn calls(plan: &Plan) -> Vec<String> {
        plan.jobs
            .iter()
            .map(|job| job.arguments.join(" "))
            .collect()
    }

    const ENTRY: &str = "\\indexentry{a}{1}\n";

    #[test]
    fn each_index_file_gets_a_call() {
        let files = [("main.idx", ENTRY), ("names.idx", ENTRY), ("main.aux", "")];
        let plan = plan_of("", &files);
        assert_eq!(
            calls(&plan),
            [
                "-t main.ilg -o main.ind main.idx",
                "-t names.ilg -o names.ind names.idx"
            ]
        );
        assert!(plan.warnings.is_empty());
    }

    #[test]
    fn an_index_without_entries_needs_no_call() {
        assert_eq!(plan_of("", &[("main.idx", "\n")]), Plan::default());
    }

    #[test]
    fn commands_of_packages_come_first() {
        let log = "runsystem(makeindex -s \"my style.ist\" main.idx)...disabled (restricted).\n\
                   Package imakeidx Warning: Remember to run xelatex again after calling\n\
                   (imakeidx)                `makeindex -lo out.ind names' on input line 7.\n\
                   runsystem(epstopdf a.eps)...executed.\n";
        let plan = plan_of(log, &[("main.idx", ENTRY), ("names.idx", ENTRY)]);
        assert_eq!(
            calls(&plan),
            ["-s my style.ist main.idx", "-lo out.ind names"]
        );
        assert_eq!(plan.jobs[0].output, "main.ind");
        assert_eq!(plan.jobs[1].input, "names.idx");
        assert_eq!(plan.jobs[1].output, "out.ind");
        assert_eq!(plan.jobs[1].transcript, "names.ilg");
    }

    #[test]
    fn incomplete_commands_are_ignored() {
        for arguments in ["", " -s", " -o x.ind", " -i", " a b", " -t"] {
            let log = format!("runsystem(makeindex{arguments})...disabled.\n");
            assert_eq!(plan_of(&log, &[]), Plan::default());
        }
        assert_eq!(
            plan_of("runsystem(\nagain after calling", &[]),
            Plan::default()
        );
    }

    #[test]
    fn glossaries_are_described_in_the_aux_file() {
        let aux = "\\relax\n\\providecommand\\@newglossary[4]{}\n\
                   \\@newglossary{main}{glg}{gls}{glo}\n\\@newglossary{acronym}{alg}{acr}{acn}\n\
                   \\@istfilename{\"main\".ist}\n\\@glsorder{letter}\n\\@input{part.aux}\n";
        let part = "\\@input{main.aux}\n\\@newglossary{odd}\n\\@newglossary{x}{xlg}{xls}{xlo}\n";
        let files = [
            ("main.aux", aux),
            ("part.aux", part),
            ("main.glo", "\\glossaryentry{a}{1}\n"),
            ("main.acn", ""),
            ("main.xlo", "\\glossaryentry{a}{1}\n"),
        ];
        let plan = plan_of("", &files);
        assert_eq!(
            calls(&plan),
            [
                "-l -s main.ist -t main.glg -o main.gls main.glo",
                "-l -s main.ist -t main.xlg -o main.xls main.xlo"
            ]
        );
        assert!(plan.jobs.iter().all(|job| job.is_glossary));
    }

    #[test]
    fn programs_that_are_not_supported_are_named() {
        let xindy = "\\@newglossary{main}{glg}{gls}{glo}\n\\@istfilename{main.xdy}\n";
        let plan = plan_of("", &[("main.aux", xindy), ("main.glo", "(indexentry)\n")]);
        assert!(plan.jobs.is_empty());
        assert!(plan.warnings[0].contains("xindy"), "{:?}", plan.warnings);

        let plan = plan_of("", &[("main.aux", "\\glsxtr@resource{src={a}}{main}\n")]);
        assert!(plan.warnings[0].contains("bib2gls"), "{:?}", plan.warnings);

        let split = "\\indexentry[nam]{Knuth}{1}\n";
        let plan = plan_of("", &[("main.idx", split)]);
        assert!(plan.jobs.is_empty());
        assert!(plan.warnings[0].contains("splitindex"));

        let log = "runsystem(texindy main.idx)...disabled (restricted).\n".repeat(2);
        let plan = plan_of(&log, &[("main.idx", ENTRY)]);
        assert_eq!(plan.jobs.len(), 1);
        assert_eq!(plan.warnings.len(), 1);
    }

    #[test]
    fn packages_decide_about_the_style() {
        let files = [("main.idx", ENTRY), ("main.glo", ENTRY)];
        let plan = plan_of("(/texmf/tex/latex/base/doc.sty)", &files);
        assert_eq!(
            calls(&plan),
            [
                "-s gind.ist -t main.ilg -o main.ind main.idx",
                "-s gglo.ist -t main.ilg -o main.gls main.glo"
            ]
        );
        let plan = plan_of("", &[("main.nlo", ENTRY)]);
        assert_eq!(
            calls(&plan),
            ["-s nomencl.ist -t main.ilg -o main.nls main.nlo"]
        );
    }

    #[test]
    fn the_package_index_chooses_extensions() {
        let source = "\\newindex{aut}{adx}{and}{Name Index} \\newindex{x";
        let files = [("main.tex", source), ("main.adx", ENTRY)];
        let plan = plan_of("(/texmf/tex/latex/index/index.sty", &files);
        assert_eq!(calls(&plan), ["-t main.ilg -o main.and main.adx"]);
        assert!(plan_of("", &files).jobs.is_empty());

        for (source, expected) in [
            ("\\newindex[thesection]{a}{b}{c}{d}", Some(("b", "c"))),
            ("\\renewindex* {a} {b}\n {c}{d}", Some(("b", "c"))),
            ("\\newindex[x{a}{b}{c}", None),
            ("\\newindexes{a}{b}{c}", None),
            ("\\newindex{a}{b}c", None),
            ("\\newindex", None),
        ] {
            assert_eq!(declared_indexes(source).next(), expected, "{source}");
        }
    }
}
