//! The project as the engines see it.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hlx_vfs::{BundleEntry, BundleProvider, ContentHash, Vfs, VfsError};

use crate::bundle::{TREE_ROOT, TexTree};
use crate::error::WasmTexError;
use crate::figures::{Figures, converted_name, original_of};
use crate::format::{contained_files, without_pdf_output};

/// Directory of the project files, which is also the engines' working directory.
pub(crate) const WORK: &str = "/work";

type Contents = Option<Arc<[u8]>>;

/// Project files, and what earlier engine runs wrote. Paths are relative to the project.
#[derive(Debug)]
pub(crate) struct Project {
    vfs: Vfs,
    main: String,
    generated: HashMap<String, Arc<[u8]>>,
    /// Files that an engine has asked for, so that a run sees each of them in one state only.
    seen: HashMap<String, Contents>,
    /// Whether a file seems to ask for the sizes of other files, which few documents do.
    uses_sizes: bool,
    figures: Arc<Figures>,
}

/// File that is not what it was, and the first byte that differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) offset: usize,
    /// Whether the change concerns a file that this one contains, see [`contained_files`].
    pub(crate) in_contained_file: bool,
}

impl Project {
    pub(crate) fn new(vfs: Vfs, main: String, figures: Arc<Figures>) -> Self {
        Self {
            vfs,
            main,
            generated: HashMap::new(),
            seen: HashMap::new(),
            uses_sizes: false,
            figures,
        }
    }

    pub(crate) fn vfs(&self) -> &Vfs {
        &self.vfs
    }

    pub(crate) const fn figures(&self) -> &Arc<Figures> {
        &self.figures
    }

    pub(crate) fn main(&self) -> &str {
        &self.main
    }

    pub(crate) fn read(&mut self, path: &str) -> Result<Contents, VfsError> {
        if let Some(bytes) = self.generated.get(path) {
            return Ok(Some(Arc::clone(bytes)));
        }
        if let Some(contents) = self.seen.get(path) {
            return Ok(contents.clone());
        }
        let contents = self.read_vfs(path)?;
        self.uses_sizes |= contents.as_deref().is_some_and(mentions_sizes);
        self.seen.insert(path.to_owned(), contents.clone());
        Ok(contents)
    }

    /// Reads the project's own version of a file.
    pub(crate) fn read_vfs(&self, path: &str) -> Result<Contents, VfsError> {
        let contents = self.read_file(path)?;
        if contents.is_none()
            && let Some(original) = original_of(path)
            && let Some(source) = self.read_file(&original)?
        {
            return Ok(self.figures.convert(&original, source));
        }
        Ok(match contents {
            Some(bytes) if path == self.main => {
                Some(without_pdf_output(&bytes).map_or(bytes, Arc::from))
            }
            contents => contents,
        })
    }

    /// The main file as it is, with `\pdfoutput`.
    pub(crate) fn main_source(&self) -> Result<Contents, VfsError> {
        self.read_file(&self.main)
    }

    /// Whether the project itself has this file.
    pub(crate) fn has_file(&self, path: &str) -> bool {
        self.vfs.resolve_path(path).is_ok_and(|file| file.is_some())
    }

    fn read_file(&self, path: &str) -> Result<Contents, VfsError> {
        match self.vfs.resolve_path(path) {
            Ok(file) => Ok(file.map(|file| file.bytes)),
            // TeX looks for names that cannot be files of the project.
            Err(VfsError::PathTraversal { .. } | VfsError::InvalidPath { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn uses_sizes(&self) -> bool {
        self.uses_sizes
    }

    /// Keeps a file that an engine wrote. The next run reads it in place of the project's own.
    pub(crate) fn write(&mut self, path: &str, bytes: &[u8]) {
        // Unchanged files stay the same allocation, by which they are compared quickly.
        if self.generated.get(path).is_none_or(|old| **old != *bytes) {
            self.generated.insert(path.to_owned(), Arc::from(bytes));
        }
    }

    /// Drops a file that an engine wrote, so that the project's own one counts again, if any.
    pub(crate) fn forget(&mut self, path: &str) {
        self.generated.remove(path);
    }

    /// Takes over a new state of the project, in which the files `touched` may have changed.
    /// Returns those that did change and that an engine has asked for.
    pub(crate) fn update(
        &mut self,
        vfs: &Vfs,
        touched: &BTreeSet<String>,
    ) -> Result<Vec<Change>, VfsError> {
        self.vfs = vfs.clone();
        // Files that were missing may exist now, also if nobody said so.
        let missing = self.seen.iter().filter(|(_, contents)| contents.is_none());
        let mut paths: BTreeSet<String> = missing.map(|(path, _)| path.clone()).collect();
        paths.extend(touched.iter().cloned());
        paths.extend(touched.iter().filter_map(|path| converted_name(path)));

        let mut changes = Vec::new();
        for path in paths {
            let own = self.read_vfs(&path)?;
            // What an engine wrote stays valid as long as the project's own file is the same, which
            // for most of them means that there is none.
            if self.seen.get(&path) == Some(&own) {
                continue;
            }
            let seen = self.seen.remove(&path);
            let Some(old) = self.generated.remove(&path).map(Some).or(seen) else {
                continue;
            };
            let new = self.read(&path)?;
            if old != new {
                let contained = |contents: &Contents| contained_files(contents.as_deref()?);
                let in_contained_file = contained(&old) != contained(&new);
                let offset = old
                    .zip(new)
                    .map_or(0, |(old, new)| common_prefix(&old, &new));
                changes.push(Change {
                    path,
                    offset,
                    in_contained_file,
                });
            }
        }
        Ok(changes)
    }
}

/// Whether TeX source may contain `\filesize`, `\pdffilesize` or `\file_size:n`.
fn mentions_sizes(source: &[u8]) -> bool {
    [&b"filesize"[..], b"file_size"]
        .iter()
        .any(|name| source.windows(name.len()).any(|part| part == *name))
}

pub(crate) fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    const BLOCK: usize = 64;
    let blocks = a
        .as_chunks::<BLOCK>()
        .0
        .iter()
        .zip(b.as_chunks::<BLOCK>().0);
    let blocks = blocks.take_while(|(a, b)| a == b).count();
    let start = blocks * BLOCK;
    let rest = a[start..].iter().zip(&b[start..]);
    start + rest.take_while(|(a, b)| a == b).count()
}

/// Makes a path absolute and removes `.`, `..` and repeated slashes.
pub(crate) fn resolve_path(name: &str) -> String {
    let directory = if name.starts_with('/') { "" } else { WORK };
    let mut parts: Vec<&str> = Vec::new();
    for part in directory.split('/').chain(name.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Path inside the project, if `path` is one.
pub(crate) fn in_project(path: &str) -> Option<&str> {
    path.strip_prefix(WORK)?.strip_prefix('/')
}

pub(crate) type SharedProject = Arc<Mutex<Project>>;

pub(crate) fn lock(project: &SharedProject) -> MutexGuard<'_, Project> {
    project.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Fonts and figures for the translator of the pages. It asks for full paths without their first
/// slash, or for bare file names.
pub(crate) struct AssetFiles {
    pub(crate) tree: Arc<TexTree>,
    pub(crate) project: Arc<Mutex<Option<SharedProject>>>,
    known: Mutex<HashMap<String, Option<BundleEntry>>>,
    errors: Mutex<BTreeSet<String>>,
}

impl AssetFiles {
    pub(crate) fn new(tree: Arc<TexTree>, project: Arc<Mutex<Option<SharedProject>>>) -> Self {
        Self {
            tree,
            project,
            known: Mutex::default(),
            errors: Mutex::default(),
        }
    }

    /// Returns what went wrong so far. The translator itself takes such files for missing.
    pub(crate) fn errors(&self) -> Vec<String> {
        let errors = self.errors.lock().unwrap_or_else(PoisonError::into_inner);
        errors.iter().cloned().collect()
    }

    fn read_tree(&self, path: &str) -> Result<Option<Arc<[u8]>>, WasmTexError> {
        if format!("/{path}").starts_with(&format!("{TREE_ROOT}/")) {
            self.tree.read(&format!("/{path}"))
        } else if path.contains('/') {
            Ok(None)
        } else {
            self.tree.read_by_name(path)
        }
    }
}

impl BundleProvider for AssetFiles {
    fn resolve_hash(&self, canonical_path: &str) -> Option<ContentHash> {
        Some(self.read_file(canonical_path).ok()??.0)
    }

    fn read_by_hash(&self, hash: ContentHash) -> Result<Option<Arc<[u8]>>, VfsError> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(known
            .values()
            .flatten()
            .find(|(known_hash, _)| *known_hash == hash)
            .map(|(_, bytes)| Arc::clone(bytes)))
    }

    fn read_file(&self, canonical_path: &str) -> Result<Option<BundleEntry>, VfsError> {
        let entry = |bytes: Arc<[u8]>| (ContentHash::hash_bytes(&bytes), bytes);
        if let Some(path) = in_project(&format!("/{canonical_path}")) {
            // Project files change, so they are not remembered here.
            let project = self.project.lock().unwrap_or_else(PoisonError::into_inner);
            return match &*project {
                Some(project) => Ok(lock(project).read(path)?.map(entry)),
                None => Ok(None),
            };
        }
        // Specials name files as the source does. What TeX itself wrote is only here.
        let is_in_tree = canonical_path.starts_with(TREE_ROOT.trim_start_matches('/'));
        let project = self.project.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(project) = project.as_ref().filter(|_| !is_in_tree)
            && let Some(bytes) = lock(project).read(canonical_path)?
        {
            return Ok(Some(entry(bytes)));
        }
        drop(project);
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = known.get(canonical_path) {
            return Ok(entry.clone());
        }
        match self.read_tree(canonical_path) {
            Ok(bytes) => {
                let entry = bytes.map(entry);
                known.insert(canonical_path.to_owned(), entry.clone());
                Ok(entry)
            }
            Err(error) => {
                let message = error.to_string();
                let mut errors = self.errors.lock().unwrap_or_else(PoisonError::into_inner);
                errors.insert(message.clone());
                Err(VfsError::ProviderError {
                    path: canonical_path.to_owned(),
                    message,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> (Vfs, Project) {
        let mut vfs = Vfs::new();
        for (path, text) in files {
            vfs.mount_file(path, text.as_bytes().to_vec()).unwrap();
        }
        (
            vfs.clone(),
            Project::new(vfs, "main.tex".to_owned(), Arc::default()),
        )
    }

    fn touched(path: &str) -> BTreeSet<String> {
        BTreeSet::from([path.to_owned()])
    }

    #[test]
    fn paths_are_relative_to_the_project() {
        assert_eq!(resolve_path("a/./b//../c.tex"), "/work/a/c.tex");
        assert_eq!(resolve_path("../../etc/passwd"), "/etc/passwd");
        assert_eq!(resolve_path("/texmf/../x"), "/x");
        assert_eq!(in_project("/work/a.tex"), Some("a.tex"));
        assert_eq!(in_project("/workshop/a.tex"), None);
    }

    #[test]
    fn prefixes_end_at_the_first_difference() {
        let mut a = vec![7u8; 200];
        assert_eq!(common_prefix(&a, &a.clone()), 200);
        let b = a.clone();
        a[150] = 8;
        assert_eq!(common_prefix(&a, &b), 150);
        assert_eq!(common_prefix(&a[..70], &b), 70);
        assert_eq!(common_prefix(&[], &b), 0);
    }

    #[test]
    fn only_files_that_were_read_count_as_changed() {
        let (mut vfs, mut project) = project(&[("main.tex", "one two"), ("other.tex", "x")]);
        assert_eq!(project.read("main.tex").unwrap().unwrap()[..], *b"one two");
        for (path, text) in [("main.tex", "one three"), ("other.tex", "y")] {
            vfs.mount_file(path, text.as_bytes().to_vec()).unwrap();
        }
        let both = BTreeSet::from(["main.tex".to_owned(), "other.tex".to_owned()]);
        let change = Change {
            path: "main.tex".to_owned(),
            offset: 5,
            in_contained_file: false,
        };
        assert_eq!(project.update(&vfs, &both).unwrap(), [change]);
        assert_eq!(project.update(&vfs, &both).unwrap(), []);
    }

    #[test]
    fn a_file_that_was_missing_is_noticed() {
        let (mut vfs, mut project) = project(&[]);
        assert_eq!(project.read("late.sty").unwrap(), None);
        vfs.mount_file("late.sty", b"%".to_vec()).unwrap();
        let changes = project.update(&vfs, &BTreeSet::new()).unwrap();
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn generated_files_replace_the_projects_until_those_change() {
        let (mut vfs, mut project) = project(&[("main.bbl", "supplied")]);
        project.write("main.bbl", b"generated");
        assert_eq!(
            project.read("main.bbl").unwrap().unwrap()[..],
            *b"generated"
        );
        vfs.mount_file("main.bbl", b"new".to_vec()).unwrap();
        assert_eq!(project.update(&vfs, &touched("main.bbl")).unwrap().len(), 1);
        assert_eq!(project.read("main.bbl").unwrap().unwrap()[..], *b"new");
    }

    #[test]
    fn edits_elsewhere_keep_generated_files() {
        let (mut vfs, mut project) = project(&[("main.tex", "one")]);
        project.read("main.tex").unwrap();
        // LaTeX looks for the `.aux` file before it writes the first one.
        assert_eq!(project.read("main.aux").unwrap(), None);
        project.write("main.aux", b"labels");
        vfs.mount_file("main.tex", b"two".to_vec()).unwrap();
        let changes = project.update(&vfs, &touched("main.tex")).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(project.read("main.aux").unwrap().unwrap()[..], *b"labels");
    }

    #[test]
    fn changes_of_contained_files_are_noticed_in_every_file() {
        let part = |text: &str| {
            [
                "\\begin{filecontents}{a.dat}\n",
                text,
                "\\end{filecontents}",
            ]
            .concat()
        };
        let (mut vfs, mut project) = project(&[("part.tex", &part("one"))]);
        project.read("part.tex").unwrap();
        for (text, expected) in [
            (part("one") + "more", false),
            (part("two") + "more", true),
            // LaTeX does not see it any more.
            ("%".to_owned() + &part("two"), true),
        ] {
            vfs.mount_file("part.tex", text.into_bytes()).unwrap();
            let changes = project.update(&vfs, &touched("part.tex")).unwrap();
            assert_eq!(changes[0].in_contained_file, expected);
        }
    }

    #[test]
    fn figures_follow_their_postscript() {
        let eps = |size: u32| format!("%!PS\n%%BoundingBox: 0 0 {size} 9\n");
        let (mut vfs, mut project) = project(&[("a/b.eps", &eps(5)), ("c.eps", "GIF")]);
        let converted = "a/b-eps-converted-to.pdf";
        let first = project.read(converted).unwrap().unwrap();
        assert!(first.starts_with(b"%PDF"));
        assert_eq!(project.read("c-eps-converted-to.pdf").unwrap(), None);
        assert_eq!(project.read("d-eps-converted-to.pdf").unwrap(), None);

        vfs.mount_file("a/b.eps", eps(6).into_bytes()).unwrap();
        let changes = project.update(&vfs, &touched("a/b.eps")).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, converted);
        assert_ne!(project.read(converted).unwrap().unwrap(), first);

        // The project's own file counts more.
        vfs.mount_file(converted, b"own".to_vec()).unwrap();
        project.update(&vfs, &touched(converted)).unwrap();
        assert_eq!(project.read(converted).unwrap().unwrap()[..], *b"own");
    }

    #[test]
    fn names_outside_the_project_do_not_exist() {
        let (_, mut project) = project(&[]);
        assert_eq!(project.read("C:/x").unwrap(), None);
        assert_eq!(project.read("").unwrap(), None);
    }
}
