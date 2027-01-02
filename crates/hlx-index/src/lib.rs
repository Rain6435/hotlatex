//! Decides which indexes and glossaries of a LaTeX document MakeIndex has to sort, and how.
//!
//! LaTeX writes the entries of an index to a file such as `main.idx`. A separate program sorts them
//! into `main.ind`, which the next run of LaTeX typesets. Users call that program by hand, with
//! options that depend on the packages. This crate finds the same calls in what LaTeX wrote. Running
//! them is up to the caller.

#![forbid(unsafe_code)]

pub mod bib2gls;
mod clash;
mod collate;
mod plan;
pub mod splitindex;
mod transcript;
pub mod xindy;

pub use bib2gls::{
    AuxGlossaryData, Bib2GlsError, Bib2GlsOutput, BibEntry, GlsRecord, ResourceSpec, SelectionMode,
    SortMode, parse_aux, parse_bib, run_bib2gls,
};
pub use clash::without_clashes;
pub use collate::CollationLocale;
pub use plan::{Pass, plan};
pub use splitindex::{
    SplitIndexError, SplitIndexOptions, SplitIndexOutput, format_theindex, split_idx,
};
pub use transcript::warnings;
pub use xindy::{
    LetterGroup, XdyStyle, XindyError, XindyMode, XindyOptions, XindyOutput, parse_xdy, run_xindy,
};

/// One call of MakeIndex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// Arguments of the program, without its name.
    pub arguments: Vec<String>,
    /// File with the unsorted entries.
    pub input: String,
    /// File that LaTeX reads in its next run.
    pub output: String,
    /// File for what MakeIndex says about the entries.
    pub transcript: String,
    /// Whether the input belongs to the package `glossaries`. Its own program repairs entries that
    /// clash, see [`without_clashes`].
    pub is_glossary: bool,
}

/// What to do after a run of LaTeX.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub jobs: Vec<Job>,
    /// Why some lists will be missing or look different.
    pub warnings: Vec<String>,
}
