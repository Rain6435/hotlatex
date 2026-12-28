use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use hlx_vfs::{FileProvider, VfsError};

use crate::error::CliError;

/// Largest project file that is handed to TeX.
const MAX_FILE_SIZE: u64 = 256 << 20;

/// Files that LaTeX writes for its next run. Those of another TeX installation may not fit.
const LEFTOVERS: [&str; 9] = [
    "log", "toc", "lof", "lot", "out", "nav", "snm", "vrb", "bcf",
];

/// The directory of the root file. TeX itself knows best which packages and figures it needs.
#[derive(Debug)]
pub(crate) struct ProjectFiles {
    root: PathBuf,
    /// Name of the root file without `.tex`, which LaTeX uses for the files that it writes.
    job_name: String,
    read: Mutex<BTreeMap<String, Arc<[u8]>>>,
}

impl ProjectFiles {
    pub(crate) fn new(root: &Path, root_vpath: &str) -> Result<Self, CliError> {
        let canonical = fs::canonicalize(root).map_err(|source| CliError::Io {
            path: root.to_path_buf(),
            source,
        })?;
        Ok(Self {
            root: canonical,
            job_name: root_vpath
                .rsplit_once('.')
                .map_or(root_vpath, |(stem, _)| stem)
                .to_owned(),
            read: Mutex::default(),
        })
    }

    /// Takes the files that were read since the last call.
    pub(crate) fn read_so_far(&self) -> BTreeMap<String, Arc<[u8]>> {
        std::mem::take(&mut *self.read.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn is_leftover(&self, path: &str) -> bool {
        path.rsplit_once('.').is_some_and(|(stem, extension)| {
            extension == "aux" || (stem == self.job_name && LEFTOVERS.contains(&extension))
        })
    }
}

impl FileProvider for ProjectFiles {
    fn read_file(&self, canonical_path: &str) -> Result<Option<Arc<[u8]>>, VfsError> {
        if self.is_leftover(canonical_path) {
            return Ok(None);
        }
        // Links must not lead out of the project, since a document can print what it reads.
        let Ok(path) = fs::canonicalize(self.root.join(canonical_path)) else {
            return Ok(None);
        };
        if !path.starts_with(&self.root) || !path.is_file() {
            return Ok(None);
        }
        let error = |message: String| VfsError::ProviderError {
            path: canonical_path.to_owned(),
            message,
        };
        let size = fs::metadata(&path).map_err(|source| error(source.to_string()))?;
        if size.len() > MAX_FILE_SIZE {
            return Err(error("the file is too large".to_owned()));
        }
        let bytes = fs::read(&path).map_err(|source| error(source.to_string()))?;
        let bytes: Arc<[u8]> = Arc::from(bytes);
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        read.insert(canonical_path.to_owned(), Arc::clone(&bytes));
        Ok(Some(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_of_the_project_are_read() {
        let base = std::env::temp_dir().join(format!("hlx-project-files-{}", std::process::id()));
        let root = base.join("paper");
        fs::create_dir_all(root.join("sub")).unwrap();
        for name in [
            "paper/main.tex",
            "paper/main.toc",
            "paper/sub/a.sty",
            "secret",
        ] {
            fs::write(base.join(name), name).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("secret"), root.join("link")).unwrap();

        let files = ProjectFiles::new(&root, "main.tex").unwrap();
        assert!(files.read_file("sub/a.sty").unwrap().is_some());
        for missing in ["main.toc", "sub", "link", "none", "../secret"] {
            assert_eq!(files.read_file(missing).unwrap(), None, "{missing}");
        }
        assert_eq!(files.read_so_far().len(), 1);
        assert!(files.read_so_far().is_empty());
        fs::remove_dir_all(base).unwrap();
    }
}
