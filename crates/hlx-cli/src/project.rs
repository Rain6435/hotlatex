use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use hlx_backend::Diagnostic;
use hlx_engine::HotLatexEngine;
use hlx_vfs::{FileId, normalize_virtual_path};

use crate::cli::BackendArg;
use crate::diff::compute_minimal_utf8_edit;
use crate::encoding::{self, Decoded};
use crate::error::CliError;
use crate::project_files::{FileRead, ProjectFiles};

const MAX_PROJECT_FILES: usize = 128;
const MAX_INCLUDE_DEPTH: usize = 32;

/// Metadata and last-known contents for a file mounted from disk into `HotLatexEngine`.
#[derive(Debug, Clone)]
pub(crate) struct TrackedFile {
    pub(crate) vpath: String,
    pub(crate) disk_path: PathBuf,
    pub(crate) is_text: bool,
    /// What `last_bytes` say, also if they are not UTF-8.
    pub(crate) last_text: Option<String>,
    pub(crate) last_bytes: Vec<u8>,
    /// Modification time from before `last_bytes` were read, so that later changes are noticed.
    pub(crate) modified: Option<SystemTime>,
    /// Encoding that `inputenc` was set to where another file includes this one.
    outer_encoding: Option<String>,
}

/// Manages a root `.tex` file and its relative `\input`/`\include`/`\includegraphics`/bibliography
/// project files.
#[derive(Debug)]
pub(crate) struct ProjectWorkspace {
    root_dir: PathBuf,
    root_vpath: String,
    root_file_id: FileId,
    files: BTreeMap<FileId, TrackedFile>,
    vpath_to_id: BTreeMap<String, FileId>,
    /// Gives access to the whole directory, for backends that find out themselves what they need.
    pub(crate) directory: Option<Arc<ProjectFiles>>,
    /// Whether the engine gets the bytes of a file that is not UTF-8 as they are. Otherwise it gets
    /// a copy in UTF-8. The file on disk stays the same in any case.
    keeps_bytes: bool,
    /// Whether the engine runs XeLaTeX, where `inputenc` accepts nothing but UTF-8.
    is_xelatex: bool,
    encoding_notes: Vec<Diagnostic>,
}

impl ProjectWorkspace {
    /// Reads `input_path`, mounts it and all resolvable relative dependencies into `engine`.
    pub(crate) fn load_into(
        input_path: &Path,
        engine: &mut HotLatexEngine,
        backend: BackendArg,
    ) -> Result<Self, CliError> {
        let root_name = input_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| CliError::InvalidPath {
                path: input_path.to_path_buf(),
                reason: "input path must have a valid UTF-8 filename".to_owned(),
            })?;
        let root_vpath =
            normalize_virtual_path(root_name).map_err(|err| CliError::InvalidPath {
                path: input_path.to_path_buf(),
                reason: err.to_string(),
            })?;

        let root_dir = match input_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };

        let directory = match backend {
            BackendArg::WasmTex => {
                let files = Arc::new(ProjectFiles::new(&root_dir, &root_vpath)?);
                engine.set_file_provider(Arc::<ProjectFiles>::clone(&files));
                Some(files)
            }
            BackendArg::Auto | BackendArg::Rust | BackendArg::Tex => None,
        };

        let (bytes, modified) = read_with_time(input_path).map_err(|source| CliError::Io {
            path: input_path.to_path_buf(),
            source,
        })?;
        let mut workspace = Self {
            root_dir,
            root_vpath: root_vpath.clone(),
            root_file_id: FileId::from_raw(0),
            files: BTreeMap::new(),
            vpath_to_id: BTreeMap::new(),
            directory,
            // This engine reads bytes like pdfTeX, and `inputenc` decodes them. TeXpresso runs
            // XeLaTeX, which expects UTF-8.
            keeps_bytes: backend == BackendArg::WasmTex,
            is_xelatex: backend == BackendArg::Tex,
            encoding_notes: Vec::new(),
        };
        let disk_path = input_path.to_path_buf();
        let (file_id, text) =
            workspace.mount_text(root_vpath, disk_path, bytes, modified, None, engine)?;
        workspace.root_file_id = file_id;

        let _ = workspace.scan_references_recursive(file_id, &text, 0, engine)?;
        workspace.mount_finished_bibliography(engine)?;
        Ok(workspace)
    }

    /// Scans `from_file_id`'s latest text for newly referenced project files and mounts them.
    pub(crate) fn discover_new_references(
        &mut self,
        from_file_id: FileId,
        engine: &mut HotLatexEngine,
    ) -> Result<Vec<FileId>, CliError> {
        let Some(text) = self
            .files
            .get(&from_file_id)
            .and_then(|f| f.last_text.clone())
        else {
            return Ok(Vec::new());
        };
        self.scan_references_recursive(from_file_id, &text, 0, engine)
    }

    /// Mounts files that the backend read from the project's directory, so that they are watched.
    pub(crate) fn track_read_files(
        &mut self,
        engine: &mut HotLatexEngine,
    ) -> Result<Vec<FileId>, CliError> {
        let mut added = Vec::new();
        let read = self.directory.as_ref().map(|files| files.read_so_far());
        for (vpath, FileRead { bytes, modified }) in read.unwrap_or_default() {
            if self.vpath_to_id.contains_key(&vpath) {
                continue;
            }
            let last_bytes = bytes.to_vec();
            let last_text = String::from_utf8(last_bytes.clone()).ok();
            let file_id = engine.mount_file(&vpath, bytes)?;
            self.vpath_to_id.insert(vpath.clone(), file_id);
            self.files.insert(
                file_id,
                TrackedFile {
                    disk_path: self.root_dir.join(&vpath),
                    vpath,
                    is_text: last_text.is_some(),
                    last_text,
                    last_bytes,
                    modified,
                    outer_encoding: None,
                },
            );
            added.push(file_id);
        }
        Ok(added)
    }

    /// Mounts a text file in any encoding, and returns its text.
    fn mount_text(
        &mut self,
        vpath: String,
        disk_path: PathBuf,
        last_bytes: Vec<u8>,
        modified: Option<SystemTime>,
        outer_encoding: Option<String>,
        engine: &mut HotLatexEngine,
    ) -> Result<(FileId, String), CliError> {
        let Decoded { text, reading } = encoding::decode(&last_bytes, outer_encoding.as_deref());
        let file_id = if self.keeps_bytes {
            engine.mount_file(&vpath, last_bytes.clone())?
        } else {
            let text = self.text_for_engine(&text).into_owned();
            engine.mount_file(&vpath, text.into_bytes())?
        };
        if !self.keeps_bytes
            && let Some(reading) = reading
        {
            self.encoding_notes.push(reading.note(file_id, &vpath));
        }
        self.vpath_to_id.insert(vpath.clone(), file_id);
        self.files.insert(
            file_id,
            TrackedFile {
                vpath,
                disk_path,
                is_text: true,
                last_text: Some(text.clone()),
                last_bytes,
                modified,
                outer_encoding,
            },
        );
        Ok((file_id, text))
    }

    /// Hands a new version of a mounted text file to the engine. Returns whether that changes
    /// what the engine sees.
    pub(crate) fn update_text(
        &mut self,
        file_id: FileId,
        new_bytes: Vec<u8>,
        engine: &mut HotLatexEngine,
    ) -> Result<bool, CliError> {
        let Some(file) = self.files.get_mut(&file_id) else {
            return Ok(false);
        };
        let Decoded { text, reading } =
            encoding::decode(&new_bytes, file.outer_encoding.as_deref());
        let old_text = file.last_text.replace(text.clone()).unwrap_or_default();
        let old_bytes = std::mem::replace(&mut file.last_bytes, new_bytes);

        let is_utf8 = reading.is_none() && std::str::from_utf8(&old_bytes).is_ok();
        if self.keeps_bytes && !is_utf8 {
            let ticket = engine.replace_contents(file_id, file.last_bytes.clone())?;
            return Ok(!ticket.was_noop);
        }
        // An edit rarely changes how the file is read, and then there is nothing new to say.
        if let Some(reading) = reading
            && let Some(file) = self.files.get(&file_id)
            && encoding::decode(&old_bytes, file.outer_encoding.as_deref())
                .reading
                .is_none_or(|old| !old.is_same(&reading))
        {
            self.encoding_notes.push(reading.note(file_id, &file.vpath));
        }
        let old_text = self.text_for_engine(&old_text);
        let new_text = self.text_for_engine(&text);
        let Some((range, replacement)) = compute_minimal_utf8_edit(&old_text, &new_text) else {
            return Ok(false);
        };
        let _ = engine.apply_edit(file_id, range, replacement)?;
        Ok(true)
    }

    /// The text of a file that the engine gets in UTF-8.
    fn text_for_engine<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.is_xelatex {
            encoding::declare_utf8(text)
        } else {
            Cow::Borrowed(text)
        }
    }

    /// Reads files again whose encoding another file sets, after that has changed.
    /// Returns whether that changes what the engine sees.
    pub(crate) fn update_encodings(
        &mut self,
        engine: &mut HotLatexEngine,
    ) -> Result<bool, CliError> {
        let is_other =
            |file: &TrackedFile| file.is_text && std::str::from_utf8(&file.last_bytes).is_err();
        if !self.files.values().any(is_other) {
            return Ok(false);
        }
        // In the order in which the files were found at first.
        let mut changed = false;
        let mut seen = BTreeSet::new();
        let mut waiting = vec![(self.root_file_id, None)];
        let bibliography = self.finished_bibliography();
        if let Some(&id) = bibliography.and_then(|vpath| self.vpath_to_id.get(&vpath)) {
            waiting.insert(0, (id, self.final_encoding()));
        }
        while let Some((id, outer)) = waiting.pop() {
            if !seen.insert(id) {
                continue;
            }
            changed |= self.set_outer_encoding(id, outer, engine)?;
            let Some(file) = self.files.get(&id).filter(|file| file.is_text) else {
                continue;
            };
            let base_dir = parent_directory(&file.vpath);
            let text = file.last_text.as_deref().unwrap_or_default();
            let references = extract_references(text, file.outer_encoding.as_deref());
            for reference in references.into_iter().rev() {
                let found = resolve_candidate_on_disk(&self.root_dir, &base_dir, &reference);
                if let Some(id) = found.and_then(|(vpath, _)| self.vpath_to_id.get(&vpath)) {
                    waiting.push((*id, reference.encoding));
                }
            }
        }
        Ok(changed)
    }

    fn set_outer_encoding(
        &mut self,
        file_id: FileId,
        outer: Option<String>,
        engine: &mut HotLatexEngine,
    ) -> Result<bool, CliError> {
        let Some(file) = self.files.get_mut(&file_id) else {
            return Ok(false);
        };
        if !file.is_text || file.outer_encoding == outer {
            return Ok(false);
        }
        let bytes = file.last_bytes.clone();
        let before = encoding::decode(&bytes, file.outer_encoding.as_deref()).reading;
        let after = encoding::decode(&bytes, outer.as_deref()).reading;
        file.outer_encoding = outer;
        if !self.keeps_bytes
            && let (Some(before), Some(after)) = (before, after)
            && !before.is_same(&after)
        {
            self.encoding_notes.push(after.note(file_id, &file.vpath));
        }
        self.update_text(file_id, bytes, engine)
    }

    /// What `inputenc` is set to at the end of the root file.
    fn final_encoding(&self) -> Option<String> {
        let text = self.source_text(self.root_file_id)?;
        encoding::declared(text).pop()
    }

    /// Path of the bibliography that BibTeX wrote for the root file.
    fn finished_bibliography(&self) -> Option<String> {
        let stem = self.root_vpath.strip_suffix(".tex")?;
        Some(format!("{stem}.bbl"))
    }

    /// Takes what there is to say about files that are not UTF-8, since the last call.
    pub(crate) fn take_encoding_notes(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.encoding_notes)
    }

    /// Whether a file may be read. Backends that see the whole directory must not get anything else
    /// through a link that leads out of it, since a document can print what it reads. The root file
    /// is what the user asked for.
    fn may_read(&self, disk_path: &Path) -> bool {
        let is_inside = |files: &Arc<ProjectFiles>| files.contains(disk_path);
        self.directory.as_ref().is_none_or(is_inside)
            || self
                .files
                .get(&self.root_file_id)
                .is_some_and(|root| root.disk_path == disk_path)
    }

    /// Reads a file of the project, and when it was modified last.
    pub(crate) fn read(&self, disk_path: &Path) -> Option<(Vec<u8>, Option<SystemTime>)> {
        self.may_read(disk_path)
            .then(|| read_with_time(disk_path).ok())
            .flatten()
    }

    /// Returns the virtual path of the root `.tex` file.
    pub(crate) fn root_vpath(&self) -> &str {
        &self.root_vpath
    }

    /// Returns the [`FileId`] of the root `.tex` file.
    pub(crate) fn root_file_id(&self) -> FileId {
        self.root_file_id
    }

    /// Returns all currently tracked file IDs in deterministic order.
    pub(crate) fn tracked_file_ids(&self) -> Vec<FileId> {
        self.files.keys().copied().collect()
    }

    /// Returns metadata for a tracked file by [`FileId`].
    pub(crate) fn file(&self, file_id: FileId) -> Option<&TrackedFile> {
        self.files.get(&file_id)
    }

    /// Returns mutable metadata for a tracked file by [`FileId`].
    pub(crate) fn file_mut(&mut self, file_id: FileId) -> Option<&mut TrackedFile> {
        self.files.get_mut(&file_id)
    }

    /// Returns a display-friendly filename for diagnostic output.
    pub(crate) fn display_name(&self, file_id: FileId) -> Option<&str> {
        self.files.get(&file_id).map(|f| f.vpath.as_str())
    }

    /// Returns the last-known UTF-8 source text for a tracked text file.
    pub(crate) fn source_text(&self, file_id: FileId) -> Option<&str> {
        self.files
            .get(&file_id)
            .and_then(|f| f.last_text.as_deref())
    }

    /// Mounts the `.bbl` file next to the root file if the project has no `.bib` file, since papers
    /// are often shared that way. Otherwise the citations come from the `.bib` files, because a
    /// `.bbl` file left by an earlier LaTeX run may be out of date.
    fn mount_finished_bibliography(&mut self, engine: &mut HotLatexEngine) -> Result<(), CliError> {
        let has_sources = self.vpath_to_id.keys().any(|path| path.ends_with(".bib"));
        let Some(vpath) = self.finished_bibliography() else {
            return Ok(());
        };
        if has_sources || self.vpath_to_id.contains_key(&vpath) {
            return Ok(());
        }
        let disk_path = self.root_dir.join(&vpath);
        let Some((last_bytes, modified)) = self.read(&disk_path) else {
            return Ok(());
        };
        let outer = self.final_encoding();
        self.mount_text(vpath, disk_path, last_bytes, modified, outer, engine)?;
        Ok(())
    }

    fn scan_references_recursive(
        &mut self,
        from_file_id: FileId,
        source: &str,
        depth: usize,
        engine: &mut HotLatexEngine,
    ) -> Result<Vec<FileId>, CliError> {
        if depth >= MAX_INCLUDE_DEPTH || self.files.len() >= MAX_PROJECT_FILES {
            return Ok(Vec::new());
        }
        let base_dir = self
            .files
            .get(&from_file_id)
            .map(|f| parent_directory(&f.vpath))
            .unwrap_or_default();
        let outer_encoding = self
            .files
            .get(&from_file_id)
            .and_then(|f| f.outer_encoding.clone());

        let mut added = Vec::new();
        for ref_item in extract_references(source, outer_encoding.as_deref()) {
            if self.files.len() >= MAX_PROJECT_FILES {
                break;
            }
            let Some((vpath, disk_path)) =
                resolve_candidate_on_disk(&self.root_dir, &base_dir, &ref_item)
            else {
                continue;
            };
            if self.vpath_to_id.contains_key(&vpath) {
                continue;
            }

            let Some((bytes, modified)) = self.read(&disk_path) else {
                continue;
            };
            if ref_item.kind != ReferenceKind::Image {
                let outer = ref_item.encoding;
                let (file_id, text) =
                    self.mount_text(vpath, disk_path, bytes, modified, outer, engine)?;
                added.push(file_id);
                if ref_item.kind == ReferenceKind::Tex {
                    let nested =
                        self.scan_references_recursive(file_id, &text, depth + 1, engine)?;
                    added.extend(nested);
                }
                continue;
            }

            let file_id = engine.mount_file(&vpath, bytes.clone())?;
            self.vpath_to_id.insert(vpath.clone(), file_id);
            self.files.insert(
                file_id,
                TrackedFile {
                    vpath,
                    disk_path,
                    is_text: false,
                    last_text: None,
                    last_bytes: bytes,
                    modified,
                    outer_encoding: None,
                },
            );
            added.push(file_id);
        }
        Ok(added)
    }
}

/// Derives a deterministic 16-byte PDF seed from the input path using BLAKE3.
pub(crate) fn deterministic_doc_seed(input_path: &Path) -> [u8; 16] {
    let canonical = fs::canonicalize(input_path).unwrap_or_else(|_| input_path.to_path_buf());
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"hlx-cli-doc-seed-v1\0");
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut seed = [0u8; 16];
    seed.copy_from_slice(&digest.as_bytes()[..16]);
    seed
}

/// Reads a file, and before that its modification time. A change in between is then noticed later.
pub(crate) fn read_with_time(path: &Path) -> std::io::Result<(Vec<u8>, Option<SystemTime>)> {
    let modified = modified_time(path);
    Ok((fs::read(path)?, modified))
}

pub(crate) fn modified_time(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn parent_directory(vpath: &str) -> String {
    vpath
        .rsplit_once('/')
        .map_or_else(String::new, |(directory, _)| directory.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReferenceKind {
    Tex,
    Image,
    Bib,
    BibStyle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileReference {
    kind: ReferenceKind,
    raw_path: String,
    /// Encoding that `inputenc` is set to at this place.
    encoding: Option<String>,
}

fn resolve_candidate_on_disk(
    root_dir: &Path,
    base_dir: &str,
    reference: &FileReference,
) -> Option<(String, PathBuf)> {
    let trimmed = reference.raw_path.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return None;
    }

    let extensions: &[&str] = match reference.kind {
        ReferenceKind::Tex => &["", ".tex"],
        ReferenceKind::Image => &["", ".png", ".jpg", ".jpeg"],
        ReferenceKind::Bib => &["", ".bib"],
        ReferenceKind::BibStyle => &["", ".bst"],
    };

    let prefixes: Vec<String> = if base_dir.is_empty() {
        vec![String::new()]
    } else {
        vec![format!("{base_dir}/"), String::new()]
    };

    for prefix in prefixes {
        for ext in extensions {
            let raw_candidate = format!("{prefix}{trimmed}{ext}");
            let Ok(vpath) = normalize_virtual_path(&raw_candidate) else {
                continue;
            };
            let mut disk_path = root_dir.to_path_buf();
            for segment in vpath.split('/') {
                disk_path.push(segment);
            }
            if disk_path.is_file() {
                return Some((vpath, disk_path));
            }
        }
    }
    None
}

/// Finds the files that `source` names. `encoding` is what `inputenc` is set to before it.
fn extract_references(source: &str, encoding: Option<&str>) -> Vec<FileReference> {
    let mut encoding = encoding.map(str::to_owned);
    let mut refs = Vec::new();
    for line in source.lines() {
        let code = strip_comment(line);
        let known = refs.len();
        scan_command_refs(code, "\\includegraphics", ReferenceKind::Image, &mut refs);
        scan_command_refs(code, "\\input", ReferenceKind::Tex, &mut refs);
        scan_command_refs(code, "\\include", ReferenceKind::Tex, &mut refs);
        scan_command_refs(code, "\\bibliography", ReferenceKind::Bib, &mut refs);
        scan_command_refs(code, "\\addbibresource", ReferenceKind::Bib, &mut refs);
        let style = "\\bibliographystyle";
        scan_command_refs(code, style, ReferenceKind::BibStyle, &mut refs);
        encoding = encoding::declared(code).pop().or(encoding);
        for reference in &mut refs[known..] {
            reference.encoding.clone_from(&encoding);
        }
    }
    refs
}

pub(crate) fn strip_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = i.saturating_add(2);
            continue;
        }
        if bytes[i] == b'%' {
            return &line[..i];
        }
        i = i.saturating_add(1);
    }
    line
}

fn scan_command_refs(line: &str, cmd: &str, kind: ReferenceKind, out: &mut Vec<FileReference>) {
    let mut search_from = 0usize;
    while let Some(rel_pos) = line[search_from..].find(cmd) {
        let start = search_from + rel_pos;
        let after_cmd = start + cmd.len();
        search_from = after_cmd;

        // Reject longer control words such as `\includegraphics` when scanning `\include`.
        if let Some(next_ch) = line[after_cmd..].chars().next()
            && next_ch.is_ascii_alphabetic()
        {
            continue;
        }

        if let Some(arg) = parse_optional_and_braced_arg(&line[after_cmd..]) {
            // Only `\bibliography{a,b}` takes a comma-separated list.
            let paths: Vec<&str> = if kind == ReferenceKind::Bib {
                arg.split(',').collect()
            } else {
                vec![arg]
            };
            for path in paths {
                let trimmed = path.trim();
                if !trimmed.is_empty() {
                    out.push(FileReference {
                        kind,
                        raw_path: trimmed.to_owned(),
                        encoding: None,
                    });
                }
            }
        }
    }
}

fn parse_optional_and_braced_arg(input: &str) -> Option<&str> {
    let mut rest = input.trim_start();
    if let Some(after_open) = rest.strip_prefix('[') {
        let mut depth = 1usize;
        let mut end_idx = None;
        for (idx, ch) in after_open.char_indices() {
            match ch {
                '[' => depth = depth.saturating_add(1),
                ']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end_idx = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = end_idx?;
        rest = after_open[close + 1..].trim_start();
    }

    let after_brace = rest.strip_prefix('{')?;
    let mut depth = 1usize;
    for (idx, ch) in after_brace.char_indices() {
        match ch {
            '{' => depth = depth.saturating_add(1),
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&after_brace[..idx]);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ReferenceKind, extract_references};

    #[test]
    fn extracts_input_include_and_includegraphics_ignoring_comments() {
        let src = "\
% \\input{ignored_comment}
\\input{chapters/intro}
\\include{appendix}
\\includegraphics[width=0.5\\textwidth]{figs/plot}
\\end{document}
";
        let refs = extract_references(src, None);
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].kind, ReferenceKind::Tex);
        assert_eq!(refs[0].raw_path, "chapters/intro");
        assert_eq!(refs[1].kind, ReferenceKind::Tex);
        assert_eq!(refs[1].raw_path, "appendix");
        assert_eq!(refs[2].kind, ReferenceKind::Image);
        assert_eq!(refs[2].raw_path, "figs/plot");
    }

    #[test]
    fn extracts_bibliography_lists_and_the_style() {
        let src =
            "\\bibliographystyle{plain}\n\\bibliography{refs, extra}\n\\addbibresource{more.bib}";
        let paths: Vec<_> = extract_references(src, None)
            .into_iter()
            .map(|r| (r.kind, r.raw_path))
            .collect();
        assert_eq!(
            paths,
            [
                (ReferenceKind::BibStyle, "plain".to_owned()),
                (ReferenceKind::Bib, "refs".to_owned()),
                (ReferenceKind::Bib, "extra".to_owned()),
                (ReferenceKind::Bib, "more.bib".to_owned()),
            ]
        );
    }
}
