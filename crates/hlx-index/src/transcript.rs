//! Reads what MakeIndex says about its input.

use crate::Job;

/// Returns the problems of a finished `job`, going by its output on the terminal and its transcript.
#[must_use]
pub fn warnings(job: &Job, status: i32, terminal: &str, transcript: &str) -> Vec<String> {
    let Job { input, output, .. } = job;
    if status != 0 {
        let reason = terminal
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("This is "));
        let reason = reason.unwrap_or("it gave no reason").trim_end_matches('.');
        return vec![format!("MakeIndex cannot make `{output}': {reason}")];
    }
    // !! Input index error (file = main.idx, line = 3):
    //    -- Illegal null field.
    // ## Warning (input = main.idx, line = 2; output = main.ind, line = 3):
    //    -- Conflicting entries: multiple encaps for the same page under same key.
    let mut rejected = Vec::new();
    let mut unclear = Vec::new();
    let mut lines = transcript.lines();
    while let Some(line) = lines.next() {
        let problems = if line.starts_with("!! Input index error") {
            &mut rejected
        } else if line.starts_with("## Warning") {
            &mut unclear
        } else {
            continue;
        };
        let number = line
            .split_once("line = ")
            .map_or("", |(_, rest)| rest)
            .split(|character: char| !character.is_ascii_digit())
            .next()
            .unwrap_or_default();
        let reason = lines.next().unwrap_or_default().trim();
        let reason = reason.strip_prefix("-- ").unwrap_or(reason);
        problems.push(format!("line {number}: {}", reason.trim_end_matches('.')));
    }
    let mut warnings = Vec::new();
    if let Some(first) = rejected.first() {
        let count = rejected.len();
        warnings.push(format!(
            "MakeIndex left out {count} of the entries in `{input}', the first in {first}"
        ));
    }
    if let Some(first) = unclear.first() {
        let count = unclear.len();
        warnings.push(format!(
            "MakeIndex doubts {count} of the entries in `{input}', the first in {first}"
        ));
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job {
            arguments: Vec::new(),
            input: "a.idx".to_owned(),
            output: "a.ind".to_owned(),
            transcript: "a.ilg".to_owned(),
            is_glossary: false,
        }
    }

    #[test]
    fn problems_are_counted() {
        let transcript = "Scanning input file a.idx....\n\
            !! Input index error (file = a.idx, line = 4):\n   -- Illegal null field.\n\
            !! Input index error (file = a.idx, line = 5):\n   -- Illegal Roman number.\n\
            done (3 entries accepted, 2 rejected).\nGenerating output file a.ind....\n\
            ## Warning (input = a.idx, line = 2; output = a.ind, line = 3):\n   -- Conflicting.\n";
        assert_eq!(
            warnings(&job(), 0, "", transcript),
            [
                "MakeIndex left out 2 of the entries in `a.idx', the first in line 4: Illegal null field",
                "MakeIndex doubts 1 of the entries in `a.idx', the first in line 2: Conflicting"
            ]
        );
        assert!(warnings(&job(), 0, "", "done (3 entries accepted, 0 rejected).").is_empty());
        assert_eq!(warnings(&job(), 0, "", "!! Input index error").len(), 1);
    }

    #[test]
    fn a_failure_is_explained() {
        let terminal =
            "This is makeindex, version 2.17.\nIndex style file x.ist not found.\nUsage\n";
        assert_eq!(
            warnings(&job(), 1, terminal, ""),
            ["MakeIndex cannot make `a.ind': Index style file x.ist not found"]
        );
        assert_eq!(warnings(&job(), 1, "", "").len(), 1);
    }
}
