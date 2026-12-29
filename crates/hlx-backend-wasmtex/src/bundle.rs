//! The packed TeX Live tree; see `tools/xetex-wasm/pack.py`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::error::WasmTexError;
use crate::format::TexFormat;

/// Where the TeX tree is mounted for the engines.
pub(crate) const TREE_ROOT: &str = "/texmf";

/// Largest file of the bundle after decompression. The formats have 37 MB.
const MAX_UNPACKED: u64 = 256 << 20;
/// Unpacked files that are kept. All that a typical document needs is a few MB.
const MAX_CACHED: usize = 256 << 20;
/// Where the engines expect their own programs, which is how they find the tree.
const PROGRAMS: [&str; 5] = [
    "/bin/xetex",
    "/bin/pdftex",
    "/bin/luahbtex",
    "/bin/bibtex",
    "/bin/makeindex",
];
/// Digits of a SHA-256 hash in the name of a blob.
const BLOB_NAME_LENGTH: usize = 20;

/// Storage of the files that `tools/xetex-wasm` builds.
///
/// Names are `index.json`, `xetex.wasm`, `pdflatex.fmt.gz` and so on, and `blobs/<hash>.gz`, with
/// `/` as separator. An implementation may download files on demand and keep them.
///
/// Damaged blobs are noticed here, since their names are hashes of their contents. That is all: the
/// index, the engines and the formats are taken as they come, and the index chooses the blobs. An
/// implementation that does not trust its source has to check these files itself.
pub trait BundleSource: Send + Sync {
    /// Reads a file, or returns `None` if the bundle has no such file.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError>;

    /// Describes for messages where the bundle is.
    fn location(&self) -> String;
}

/// Bundle in a local directory.
#[derive(Debug, Clone)]
pub struct DirectoryBundle {
    root: PathBuf,
}

impl DirectoryBundle {
    /// Uses the bundle in `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl BundleSource for DirectoryBundle {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
        let path = self.root.join(name);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(WasmTexError::BundleIo { path, source }),
        }
    }

    fn location(&self) -> String {
        self.root.display().to_string()
    }
}

pub(crate) fn read_required(
    source: &dyn BundleSource,
    name: &str,
) -> Result<Vec<u8>, WasmTexError> {
    source
        .read(name)?
        .ok_or_else(|| WasmTexError::BundleFileMissing {
            name: name.to_owned(),
            location: source.location(),
        })
}

#[derive(Deserialize)]
struct Index {
    /// Name of each blob.
    blobs: Vec<String>,
    directories: BTreeMap<String, Directory>,
}

#[derive(Deserialize)]
struct Directory {
    files: Vec<String>,
    blob: DirectoryBlobs,
}

/// Path and contents of a file in a blob.
type BlobFile = (String, Arc<[u8]>);

/// One blob for all files of a directory, or one for each.
#[derive(Deserialize)]
#[serde(untagged)]
enum DirectoryBlobs {
    One(usize),
    Each(Vec<usize>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Directory,
}

/// Read-only TeX Live tree whose files are unpacked when an engine first opens them.
pub(crate) struct TexTree {
    source: Arc<dyn BundleSource>,
    blobs: Vec<String>,
    blob_of: HashMap<String, usize>,
    directories: HashSet<String>,
    /// The list of all files that Kpathsea searches.
    listing: Arc<[u8]>,
    path_of_name: OnceLock<HashMap<String, String>>,
    unpacked: Mutex<Unpacked>,
    formats: Mutex<HashMap<&'static str, Arc<[u8]>>>,
}

#[derive(Default)]
struct Unpacked {
    files: HashMap<String, Arc<[u8]>>,
    size: usize,
}

impl TexTree {
    pub(crate) fn load(source: Arc<dyn BundleSource>) -> Result<Self, WasmTexError> {
        const NAME: &str = "index.json";
        let corrupt = |reason: String| WasmTexError::BundleCorrupt {
            name: NAME.to_owned(),
            reason,
        };
        let index: Index = serde_json::from_slice(&read_required(source.as_ref(), NAME)?)
            .map_err(|error| corrupt(error.to_string()))?;
        // Names become part of paths.
        if let Some(name) = index.blobs.iter().find(|name| !is_blob_name(name)) {
            return Err(corrupt(format!("`{name}` is not the name of a blob")));
        }

        let mut tree = Self {
            source,
            blobs: index.blobs,
            blob_of: HashMap::new(),
            directories: HashSet::new(),
            listing: Arc::from([]),
            path_of_name: OnceLock::new(),
            unpacked: Mutex::default(),
            formats: Mutex::default(),
        };
        let mut listing =
            "% ls-R -- filename database for kpathsea; do not change this line.\n".to_owned();
        for (directory, Directory { files, blob }) in &index.directories {
            let prefix = match directory.as_str() {
                "" => TREE_ROOT.to_owned(),
                directory => format!("{TREE_ROOT}/{directory}"),
            };
            tree.add_directory(&prefix);
            listing.push_str(if directory.is_empty() { "\n." } else { "\n./" });
            listing.push_str(directory);
            listing.push_str(":\n");
            for (number, name) in files.iter().enumerate() {
                let blob = match blob {
                    DirectoryBlobs::One(blob) => Some(*blob),
                    DirectoryBlobs::Each(blobs) => blobs.get(number).copied(),
                };
                let blob = blob
                    .filter(|blob| *blob < tree.blobs.len())
                    .ok_or_else(|| corrupt(format!("`{directory}/{name}` has no blob")))?;
                tree.blob_of.insert(format!("{prefix}/{name}"), blob);
                listing.push_str(name);
                listing.push('\n');
            }
        }
        tree.listing = Arc::from(listing.into_bytes());
        for directory in ["bin", "web2c"] {
            tree.add_directory(&format!("{TREE_ROOT}/{directory}"));
        }
        Ok(tree)
    }

    pub(crate) fn stat(&self, path: &str) -> Option<EntryKind> {
        if self.is_virtual(path) || self.blob_of.contains_key(path) {
            Some(EntryKind::File)
        } else {
            self.directories
                .contains(path)
                .then_some(EntryKind::Directory)
        }
    }

    pub(crate) fn read(&self, path: &str) -> Result<Option<Arc<[u8]>>, WasmTexError> {
        if let Some(name) = path.strip_prefix(TREE_ROOT) {
            match name {
                "/ls-R" => return Ok(Some(Arc::clone(&self.listing))),
                name if PROGRAMS.contains(&name) => return Ok(Some(Arc::from([]))),
                _ => {}
            }
            if let Some(format) = TexFormat::ALL
                .into_iter()
                .find(|format| name == format.path())
            {
                return self.read_format(format).map(Some);
            }
        }
        let Some(&blob) = self.blob_of.get(path) else {
            return Ok(None);
        };
        let mut unpacked = self.unpacked.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(bytes) = unpacked.files.get(path) {
            return Ok(Some(Arc::clone(bytes)));
        }
        let name = &self.blobs[blob];
        let files = self.read_blob(name)?;
        let added: usize = files.iter().map(|(_, bytes)| bytes.len()).sum();
        if unpacked.size + added > MAX_CACHED {
            *unpacked = Unpacked::default();
        }
        unpacked.size += added;
        let mut wanted = None;
        for (file, bytes) in files {
            if file == path {
                wanted = Some(Arc::clone(&bytes));
            }
            unpacked.files.insert(file, bytes);
        }
        match wanted {
            Some(bytes) => Ok(Some(bytes)),
            None => Err(blob_error(name, format!("it does not contain {path}"))),
        }
    }

    /// Reads the first file with the given name, wherever it is.
    pub(crate) fn read_by_name(&self, name: &str) -> Result<Option<Arc<[u8]>>, WasmTexError> {
        let paths = self.path_of_name.get_or_init(|| {
            let mut paths: Vec<&String> = self.blob_of.keys().collect();
            paths.sort_unstable();
            let mut path_of_name = HashMap::new();
            for path in paths {
                let name = path.rsplit('/').next().unwrap_or(path);
                path_of_name
                    .entry(name.to_owned())
                    .or_insert_with(|| path.clone());
            }
            path_of_name
        });
        match paths.get(name) {
            Some(path) => self.read(path),
            None => Ok(None),
        }
    }

    fn is_virtual(&self, path: &str) -> bool {
        path.strip_prefix(TREE_ROOT).is_some_and(|name| {
            name == "/ls-R"
                || PROGRAMS.contains(&name)
                || TexFormat::ALL
                    .into_iter()
                    .any(|format| name == format.path())
        })
    }

    /// Whether the bundle has `format`.
    pub(crate) fn has_format(&self, format: TexFormat) -> Result<bool, WasmTexError> {
        match self.read_format(format) {
            Ok(_) => Ok(true),
            Err(WasmTexError::BundleFileMissing { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn read_format(&self, format: TexFormat) -> Result<Arc<[u8]>, WasmTexError> {
        let mut formats = self.formats.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(bytes) = formats.get(format.name()) {
            return Ok(Arc::clone(bytes));
        }
        let name = format!("{}.fmt.gz", format.name());
        let raw = gunzip(&name, &read_required(self.source.as_ref(), &name)?)?;
        let bytes: Arc<[u8]> = Arc::from(raw);
        formats.insert(format.name(), Arc::clone(&bytes));
        Ok(bytes)
    }

    fn read_blob(&self, name: &str) -> Result<Vec<BlobFile>, WasmTexError> {
        let file = format!("blobs/{name}.gz");
        let raw = gunzip(&file, &read_required(self.source.as_ref(), &file)?)?;
        let mut hash = String::new();
        for byte in Sha256::digest(&raw) {
            hash.push_str(&format!("{byte:02x}"));
        }
        if !hash.starts_with(name) {
            return Err(blob_error(name, "its contents do not fit its name"));
        }
        parse_blob(&raw).ok_or_else(|| blob_error(name, "its table of contents is wrong"))
    }

    fn add_directory(&mut self, path: &str) {
        let mut path = path;
        while !path.is_empty() && self.directories.insert(path.to_owned()) {
            path = path.rfind('/').map_or("", |end| &path[..end]);
        }
    }
}

fn blob_error(name: &str, reason: impl Into<String>) -> WasmTexError {
    WasmTexError::BundleCorrupt {
        name: format!("blobs/{name}.gz"),
        reason: reason.into(),
    }
}

fn is_blob_name(name: &str) -> bool {
    name.len() == BLOB_NAME_LENGTH && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Splits a blob into its files: the length of a JSON header, the header, and the contents.
fn parse_blob(raw: &[u8]) -> Option<Vec<BlobFile>> {
    let (length, rest) = raw.split_first_chunk::<4>()?;
    let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
    let header: Vec<(String, usize)> = serde_json::from_slice(rest.get(..length)?).ok()?;
    let mut contents = rest.get(length..)?;
    let mut files = Vec::with_capacity(header.len());
    for (path, size) in header {
        let (file, rest) = contents.split_at_checked(size)?;
        files.push((format!("{TREE_ROOT}/{path}"), Arc::from(file)));
        contents = rest;
    }
    Some(files)
}

fn gunzip(name: &str, compressed: &[u8]) -> Result<Vec<u8>, WasmTexError> {
    let corrupt = |reason: String| WasmTexError::BundleCorrupt {
        name: name.to_owned(),
        reason,
    };
    let mut raw = Vec::new();
    flate2::read::GzDecoder::new(compressed)
        .take(MAX_UNPACKED + 1)
        .read_to_end(&mut raw)
        .map_err(|error| corrupt(error.to_string()))?;
    if raw.len() as u64 > MAX_UNPACKED {
        return Err(corrupt("it is too large".to_owned()));
    }
    Ok(raw)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    /// Bundle in memory.
    #[derive(Default)]
    pub(crate) struct Files(pub(crate) HashMap<String, Vec<u8>>);

    impl BundleSource for Files {
        fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
            Ok(self.0.get(name).cloned())
        }

        fn location(&self) -> String {
            "memory".to_owned()
        }
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// Returns the name of a blob with the file `tex/a.sty`, and the blob.
    fn blob(contents: &str) -> (String, Vec<u8>) {
        let header = format!("[[\"tex/a.sty\",{}]]", contents.len());
        let mut raw = u32::try_from(header.len()).unwrap().to_le_bytes().to_vec();
        raw.extend_from_slice(header.as_bytes());
        raw.extend_from_slice(contents.as_bytes());
        let hash = Sha256::digest(&raw);
        let name = hash[..10].iter().map(|byte| format!("{byte:02x}"));
        (name.collect(), raw)
    }

    /// Bundle with the file `tex/a.sty`.
    pub(crate) fn bundle(contents: &str) -> (Files, String) {
        let (name, raw) = blob(contents);
        let index = format!(
            r#"{{"blobs":["{name}"],"directories":{{"tex":{{"files":["a.sty"],"blob":0}}}}}}"#
        );
        let file = format!("blobs/{name}.gz");
        let files = [
            ("index.json".to_owned(), index.into_bytes()),
            (file.clone(), gzip(&raw)),
        ];
        (Files(HashMap::from(files)), file)
    }

    fn read(files: Files) -> Result<Option<Arc<[u8]>>, WasmTexError> {
        TexTree::load(Arc::new(files))?.read("/texmf/tex/a.sty")
    }

    #[test]
    fn files_are_found_and_unpacked() {
        let tree = TexTree::load(Arc::new(bundle("macros").0)).unwrap();
        for bytes in [tree.read("/texmf/tex/a.sty"), tree.read_by_name("a.sty")] {
            assert_eq!(bytes.unwrap().unwrap()[..], *b"macros");
        }
        assert_eq!(tree.stat("/texmf/tex/a.sty"), Some(EntryKind::File));
        assert_eq!(tree.stat("/texmf/tex"), Some(EntryKind::Directory));
        assert_eq!(tree.stat("/texmf/tex/b.sty"), None);
        assert_eq!(tree.read("/texmf/tex/b.sty").unwrap(), None);
        let listing = tree.read("/texmf/ls-R").unwrap().unwrap();
        assert!(String::from_utf8_lossy(&listing).contains("\n./tex:\na.sty\n"));
    }

    #[test]
    fn missing_files_are_named() {
        let error = read(Files::default()).unwrap_err();
        assert!(
            matches!(error, WasmTexError::BundleFileMissing { name, .. } if name == "index.json")
        );
        let (mut files, blob) = bundle("macros");
        files.0.remove(&blob);
        let error = read(files).unwrap_err();
        assert!(matches!(error, WasmTexError::BundleFileMissing { name, .. } if name == blob));
    }

    #[test]
    fn damaged_blobs_are_refused() {
        let (_, other) = self::blob("other macros");
        let (_, name) = bundle("macros");
        let whole = bundle("macros").0.0[&name].clone();
        let mut flipped = whole.clone();
        flipped[whole.len() / 2] ^= 1;
        for damaged in [
            Vec::new(),
            whole[..whole.len() - 9].to_vec(),
            flipped,
            // Intact, but not the file that the index means.
            gzip(&other),
        ] {
            let (mut files, name) = bundle("macros");
            files.0.insert(name.clone(), damaged);
            let error = read(files).unwrap_err();
            assert!(
                matches!(error, WasmTexError::BundleCorrupt { name: found, .. } if found == name)
            );
        }
    }

    #[test]
    fn impossible_tables_of_contents_are_refused() {
        for raw in [
            &b""[..],
            b"\xff\xff\xff\xff[]",
            b"\x02\0\0\0{}",
            b"\x0a\0\0\0[[\"a\",99]]x",
        ] {
            assert!(parse_blob(raw).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn a_damaged_index_is_refused() {
        for index in [
            "{",
            r#"{"blobs":["../../../etc/passwd0"],"directories":{}}"#,
            r#"{"blobs":[],"directories":{"tex":{"files":["a.sty"],"blob":0}}}"#,
            r#"{"blobs":[],"directories":{"tex":{"files":["a.sty"],"blob":[]}}}"#,
        ] {
            let files = HashMap::from([("index.json".to_owned(), index.as_bytes().to_vec())]);
            let error = read(Files(files)).unwrap_err();
            assert!(
                matches!(error, WasmTexError::BundleCorrupt { .. }),
                "{index}"
            );
        }
    }
}
