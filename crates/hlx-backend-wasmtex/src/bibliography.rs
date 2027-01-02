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

/// Errors returned when compiling a bibliography glob pattern.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum GlobError {
    /// A `[` character class was never closed with `]`.
    #[error("unclosed character class in glob pattern `{pattern}`")]
    UnclosedClass {
        /// The invalid pattern.
        pattern: String,
    },

    /// A backslash appeared at the very end of the pattern.
    #[error("trailing backslash in glob pattern `{pattern}`")]
    TrailingEscape {
        /// The invalid pattern.
        pattern: String,
    },

    /// A range inside `[...]` has a start character greater than its end character.
    #[error("invalid character range `{start}-{end}` in glob pattern `{pattern}`")]
    InvalidRange {
        /// The invalid pattern.
        pattern: String,
        /// Range start character.
        start: char,
        /// Range end character.
        end: char,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum ClassItem {
    Single(char),
    Range(char, char),
}

#[cfg_attr(not(test), allow(dead_code))]
impl ClassItem {
    fn matches(&self, ch: char) -> bool {
        match *self {
            Self::Single(c) => ch == c,
            Self::Range(start, end) => start <= ch && ch <= end,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum GlobToken {
    Literal(char),
    /// `?`: matches any single character except `/`.
    AnyChar,
    /// `*`: matches zero or more characters except `/`.
    AnySegment,
    /// `**`: matches zero or more characters including `/`.
    AnyPath,
    /// `**/`: matches zero characters, or any prefix ending with `/`.
    AnyDirPrefix,
    /// `[...]`: matches a single character except `/`.
    CharClass {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

/// A compiled glob pattern for matching project VFS paths.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct GlobPattern {
    tokens: Vec<GlobToken>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl GlobPattern {
    /// Compiles a glob pattern supporting `*`, `**`, `?`, character classes `[...]`,
    /// and backslash escapes.
    pub(crate) fn compile(pattern: &str) -> Result<Self, GlobError> {
        let normalized = strip_leading_dot_slash(pattern);
        let chars: Vec<char> = normalized.chars().collect();
        let mut tokens = Vec::new();
        let mut i = 0;

        while i < chars.len() {
            match chars[i] {
                '\\' => {
                    let Some(&escaped) = chars.get(i + 1) else {
                        return Err(GlobError::TrailingEscape {
                            pattern: pattern.to_owned(),
                        });
                    };
                    tokens.push(GlobToken::Literal(escaped));
                    i += 2;
                }
                '*' => {
                    let mut star_count = 0;
                    while i < chars.len() && chars[i] == '*' {
                        star_count += 1;
                        i += 1;
                    }
                    if star_count >= 2 {
                        if chars.get(i) == Some(&'/') {
                            tokens.push(GlobToken::AnyDirPrefix);
                            i += 1;
                        } else {
                            tokens.push(GlobToken::AnyPath);
                        }
                    } else {
                        tokens.push(GlobToken::AnySegment);
                    }
                }
                '?' => {
                    tokens.push(GlobToken::AnyChar);
                    i += 1;
                }
                '[' => {
                    let (token, next) = parse_char_class(pattern, &chars, i + 1)?;
                    tokens.push(token);
                    i = next;
                }
                ch => {
                    tokens.push(GlobToken::Literal(ch));
                    i += 1;
                }
            }
        }

        Ok(Self { tokens })
    }

    /// Returns `true` if `path` matches this compiled glob pattern.
    ///
    /// Runs in `O(pattern_tokens * path_chars)` time with no recursion or backtracking blowup.
    pub(crate) fn matches(&self, path: &str) -> bool {
        let normalized = strip_leading_dot_slash(path);
        let text: Vec<char> = normalized.chars().collect();
        let m = self.tokens.len();
        let n = text.len();

        let mut dp = vec![vec![false; n + 1]; m + 1];
        dp[0][0] = true;

        for ti in 0..m {
            match &self.tokens[ti] {
                GlobToken::AnySegment | GlobToken::AnyPath | GlobToken::AnyDirPrefix => {
                    dp[ti + 1][0] = dp[ti][0];
                }
                GlobToken::Literal(_) | GlobToken::AnyChar | GlobToken::CharClass { .. } => {}
            }

            for ci in 0..n {
                let ch = text[ci];
                let matched = match &self.tokens[ti] {
                    GlobToken::Literal(lit) => dp[ti][ci] && ch == *lit,
                    GlobToken::AnyChar => dp[ti][ci] && ch != '/',
                    GlobToken::CharClass { negated, items } => {
                        dp[ti][ci]
                            && ch != '/'
                            && (items.iter().any(|item| item.matches(ch)) != *negated)
                    }
                    GlobToken::AnySegment => dp[ti][ci + 1] || (dp[ti + 1][ci] && ch != '/'),
                    GlobToken::AnyPath => dp[ti][ci + 1] || dp[ti + 1][ci],
                    GlobToken::AnyDirPrefix => dp[ti][ci + 1] || (ch == '/' && dp[ti][ci]),
                };
                if matched {
                    dp[ti + 1][ci + 1] = true;
                }
            }

            // `AnyDirPrefix` can also match any prefix ending at `/` (e.g. `a/b/`).
            if matches!(self.tokens[ti], GlobToken::AnyDirPrefix) {
                let mut can_start_dir = dp[ti][0];
                for ci in 0..n {
                    if can_start_dir && text[ci] == '/' {
                        dp[ti + 1][ci + 1] = true;
                    }
                    can_start_dir |= dp[ti][ci + 1];
                }
            }
        }

        dp[m][n]
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn strip_leading_dot_slash(mut path: &str) -> &str {
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    path
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_char_class(
    pattern: &str,
    chars: &[char],
    mut i: usize,
) -> Result<(GlobToken, usize), GlobError> {
    let mut negated = false;
    if matches!(chars.get(i), Some('!' | '^')) {
        negated = true;
        i += 1;
    }

    let mut items = Vec::new();
    let start_i = i;
    while i < chars.len() {
        let ch = chars[i];
        if ch == ']' && i > start_i {
            return Ok((GlobToken::CharClass { negated, items }, i + 1));
        }

        let c = if ch == '\\' {
            let Some(&escaped) = chars.get(i + 1) else {
                return Err(GlobError::TrailingEscape {
                    pattern: pattern.to_owned(),
                });
            };
            i += 2;
            escaped
        } else {
            i += 1;
            ch
        };

        if chars.get(i) == Some(&'-')
            && let Some(&next_ch) = chars.get(i + 1)
            && next_ch != ']'
        {
            let end = if next_ch == '\\' {
                let Some(&escaped_end) = chars.get(i + 2) else {
                    return Err(GlobError::TrailingEscape {
                        pattern: pattern.to_owned(),
                    });
                };
                i += 3;
                escaped_end
            } else {
                i += 2;
                next_ch
            };
            if c > end {
                return Err(GlobError::InvalidRange {
                    pattern: pattern.to_owned(),
                    start: c,
                    end,
                });
            }
            items.push(ClassItem::Range(c, end));
        } else {
            items.push(ClassItem::Single(c));
        }
    }

    Err(GlobError::UnclosedClass {
        pattern: pattern.to_owned(),
    })
}

/// Returns `true` if `path` matches the glob `pattern`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn matches_glob(pattern: &str, path: &str) -> Result<bool, GlobError> {
    Ok(GlobPattern::compile(pattern)?.matches(path))
}

/// Expands a `\addbibresource[glob]{...}` pattern against the project's VFS file paths.
///
/// Matches are deduplicated and returned in deterministic lexicographical order.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn expand_glob<'a>(
    pattern: &str,
    files: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<String>, GlobError> {
    let compiled = GlobPattern::compile(pattern)?;
    let matches: BTreeSet<String> = files
        .into_iter()
        .filter(|path| compiled.matches(path))
        .map(ToOwned::to_owned)
        .collect();
    Ok(matches.into_iter().collect())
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

    #[test]
    fn glob_matches_basic_wildcards_and_does_not_cross_slash() {
        assert!(matches_glob("*.bib", "refs.bib").unwrap());
        assert!(matches_glob("*.bib", "./refs.bib").unwrap());
        assert!(matches_glob("./*.bib", "refs.bib").unwrap());
        assert!(!matches_glob("*.bib", "bib/refs.bib").unwrap());
        assert!(matches_glob("ref?.bib", "refs.bib").unwrap());
        assert!(matches_glob("ref?.bib", "ref1.bib").unwrap());
        assert!(!matches_glob("ref?.bib", "ref12.bib").unwrap());
        assert!(!matches_glob("ref?.bib", "ref/.bib").unwrap());
    }

    #[test]
    fn glob_matches_nested_paths_with_double_star() {
        assert!(matches_glob("**/*.bib", "refs.bib").unwrap());
        assert!(matches_glob("**/*.bib", "bib/refs.bib").unwrap());
        assert!(matches_glob("**/*.bib", "a/b/c/refs.bib").unwrap());
        assert!(!matches_glob("**/*.bib", "a/b/notes.txt").unwrap());
        assert!(matches_glob("chapters/**/*.bib", "chapters/ch1.bib").unwrap());
        assert!(matches_glob("chapters/**/*.bib", "chapters/sub/ch1.bib").unwrap());
        assert!(!matches_glob("chapters/**/*.bib", "other/ch1.bib").unwrap());
        assert!(matches_glob("refs/**", "refs/a/b.bib").unwrap());
    }

    #[test]
    fn glob_supports_character_classes_and_escapes() {
        assert!(matches_glob("[ab].bib", "a.bib").unwrap());
        assert!(matches_glob("[ab].bib", "b.bib").unwrap());
        assert!(!matches_glob("[ab].bib", "c.bib").unwrap());
        assert!(matches_glob("[a-c]*.bib", "alpha.bib").unwrap());
        assert!(!matches_glob("[a-c]*.bib", "delta.bib").unwrap());
        assert!(matches_glob("[!0-9]*.bib", "refs.bib").unwrap());
        assert!(!matches_glob("[!0-9]*.bib", "1refs.bib").unwrap());
        assert!(matches_glob("[^0-9]*.bib", "refs.bib").unwrap());
        assert!(!matches_glob("[^0-9]*.bib", "9refs.bib").unwrap());
        assert!(!matches_glob("[!a]", "/").unwrap());
        assert!(matches_glob("[]a].bib", "].bib").unwrap());
        assert!(matches_glob("[]a].bib", "a.bib").unwrap());
        assert!(matches_glob("a[-z].bib", "a-.bib").unwrap());
        assert!(matches_glob("a[-z].bib", "az.bib").unwrap());
        assert!(matches_glob("\\*.bib", "*.bib").unwrap());
        assert!(!matches_glob("\\*.bib", "refs.bib").unwrap());
        assert!(matches_glob("\\?.bib", "?.bib").unwrap());
    }

    #[test]
    fn expand_glob_returns_deterministic_sorted_unique_paths() {
        let files = [
            "z.bib",
            "bib/b.bib",
            "a.bib",
            "bib/a.bib",
            "a.bib",
            "notes.tex",
            "bib/sub/c.bib",
        ];
        assert_eq!(expand_glob("*.bib", files).unwrap(), vec!["a.bib", "z.bib"]);
        assert_eq!(
            expand_glob("**/*.bib", files).unwrap(),
            vec!["a.bib", "bib/a.bib", "bib/b.bib", "bib/sub/c.bib", "z.bib"]
        );
        assert_eq!(
            expand_glob("bib/*.bib", files).unwrap(),
            vec!["bib/a.bib", "bib/b.bib"]
        );
        assert!(expand_glob("missing/*.bib", files).unwrap().is_empty());
    }

    #[test]
    fn glob_rejects_malformed_patterns_without_panicking() {
        assert_eq!(
            matches_glob("[abc.bib", "a.bib"),
            Err(GlobError::UnclosedClass {
                pattern: "[abc.bib".to_owned(),
            })
        );
        assert_eq!(
            matches_glob("refs.bib\\", "refs.bib"),
            Err(GlobError::TrailingEscape {
                pattern: "refs.bib\\".to_owned(),
            })
        );
        assert_eq!(
            matches_glob("[z-a].bib", "m.bib"),
            Err(GlobError::InvalidRange {
                pattern: "[z-a].bib".to_owned(),
                start: 'z',
                end: 'a',
            })
        );
    }
}
