//! When BibTeX has to run, and what its log says.

use std::collections::BTreeSet;

use hlx_vfs::VfsError;

use crate::project::Project;

/// Returns the lines of the `.aux` files that BibTeX reads, or `None` if the document has no
/// bibliography.
pub(crate) fn commands(project: &mut Project, aux: &str) -> Result<Option<String>, VfsError> {
    let mut commands = String::new();
    let mut waiting = vec![aux.to_owned()];
    let mut visited = BTreeSet::new();
    let mut wanted = false;
    while let Some(path) = waiting.pop() {
        if !visited.insert(path.clone()) {
            continue;
        }
        let Some(bytes) = project.read(&path)? else {
            continue;
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            if let Some(rest) = line.strip_prefix("\\@input{") {
                waiting.extend(rest.split_once('}').map(|(nested, _)| nested.to_owned()));
            } else if ["\\citation{", "\\bibdata{", "\\bibstyle{"]
                .iter()
                .any(|command| line.starts_with(command))
            {
                wanted |= line.starts_with("\\bibdata{");
                commands.push_str(line);
                commands.push('\n');
            }
        }
    }
    Ok(wanted.then_some(commands))
}

/// Returns the lines of a BibTeX log about `.bib` or `.bst` files that it could not find.
///
/// Papers from arXiv often come with the finished `.bbl` file only, which is then better than the
/// output of that run.
pub(crate) fn missing_sources(log: &str) -> impl Iterator<Item = &str> {
    log.lines().filter(|line| {
        ["database", "style"].iter().any(|kind| {
            line.strip_prefix("I couldn't open ")
                .and_then(|rest| rest.strip_prefix(kind))
                .is_some_and(|rest| rest.starts_with(" file "))
        })
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hlx_vfs::Vfs;

    use super::*;

    fn project(files: &[(&str, &str)]) -> Project {
        let mut project = Project::new(Vfs::new(), "main.tex".to_owned(), Arc::default());
        for (path, text) in files {
            project.write(path, text.as_bytes());
        }
        project
    }

    #[test]
    fn commands_of_nested_files_are_found() {
        let mut project = project(&[
            ("main.aux", "\\relax\n\\@input{ch.aux}\n\\bibdata{refs}\n"),
            (
                "ch.aux",
                "\\citation{a}\n\\newlabel{x}{}\n\\@input{main.aux}\n",
            ),
        ]);
        let found = commands(&mut project, "main.aux").unwrap();
        assert_eq!(found.as_deref(), Some("\\bibdata{refs}\n\\citation{a}\n"));
    }

    #[test]
    fn documents_without_a_database_need_no_bibtex() {
        let mut project = project(&[("main.aux", "\\citation{a}\n")]);
        assert_eq!(commands(&mut project, "main.aux").unwrap(), None);
        assert_eq!(commands(&mut project, "other.aux").unwrap(), None);
    }

    #[test]
    fn a_missing_database_or_style_is_noticed() {
        let log = "The style file: plain.bst\nI couldn't open database file refs.bib\n---line 3\n";
        assert_eq!(missing_sources(log).count(), 1);
        assert_eq!(
            missing_sources("I couldn't open style file mine.bst\n").count(),
            1
        );
        let log = "Warning--I didn't find a database entry for \"a\"\n";
        assert_eq!(missing_sources(log).count(), 0);
    }
}
