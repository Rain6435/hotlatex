//! TeX files that are downloaded when a document first needs them.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::Duration;

use flate2::read::GzDecoder;
use hlx_backend_wasmtex::{BundleSource, WasmTexError};
use sha2::{Digest, Sha256};
use ureq::Agent;

use crate::error::CliError;

/// Where the files come from unless the environment names another place.
const DEFAULT_URL: &str = "https://hotlatex-demo.brosimo.workers.dev/tex";
/// Another server with these files, or nothing to download none.
const URL_ENV: &str = "HLX_TEX_URL";
/// Folder for the downloaded files instead of the one of the user.
const CACHE_ENV: &str = "HLX_TEX_CACHE";

/// Checksums of the engines, the formats and the index that this version works with, as `sha256sum`
/// writes them. The index names all other files by their checksums.
const CHECKSUMS: &str = include_str!("../tex-files.txt");

/// Largest file, packed or not.
const MAX_SIZE: u64 = 64 << 20;
const ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Time for one file.
const TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum number of concurrent file downloads when pre-fetching.
const DOWNLOAD_WORKERS: usize = 8;

/// Summary returned after pre-fetching a batch of TeX files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FetchSummary {
    /// Files downloaded from the server during this call.
    pub(crate) downloaded: usize,
    /// Files that were already present in the local cache.
    pub(crate) already_cached: usize,
    /// Files reported as missing (404) by the server.
    pub(crate) missing: usize,
    /// Total compressed bytes downloaded during this call.
    pub(crate) bytes: u64,
}

/// Resolves the TeX file cache directory from `HLX_TEX_CACHE` or the user's cache folder.
pub(crate) fn cache_dir_from_environment() -> Result<PathBuf, CliError> {
    std::env::var_os(CACHE_ENV)
        .map(PathBuf::from)
        .or_else(|| Some(directories::BaseDirs::new()?.cache_dir().join("hotlatex")))
        .ok_or_else(|| CliError::TexFiles {
            reason: "there is no folder for the downloaded TeX files".to_owned(),
        })
}

/// Empties the TeX file cache directory if it exists. Returns `true` if a directory was removed.
pub(crate) fn clear_cache_dir(cache: &Path) -> Result<bool, CliError> {
    match std::fs::remove_dir_all(cache) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CliError::Io {
            path: cache.to_path_buf(),
            source,
        }),
    }
}

/// Returns all `(sha256, filename)` entries embedded in `tex-files.txt`.
pub(crate) fn checksum_entries() -> Vec<(&'static str, &'static str)> {
    CHECKSUMS
        .lines()
        .filter_map(|line| line.split_once("  "))
        .collect()
}

/// Returns the candidate URLs to try for `name` (preferring checksum-named paths for
/// non-blob files so older `hlx` versions keep working when the server updates).
pub(crate) fn candidate_urls(base_url: &str, name: &str, hash: &str, is_blob: bool) -> Vec<String> {
    let base = base_url.trim_end_matches('/');
    if is_blob {
        vec![format!("{base}/{name}")]
    } else {
        vec![format!("{base}/files/{hash}"), format!("{base}/{name}")]
    }
}

/// Downloads files, checks them, and keeps them for the next time.
pub(crate) struct TexFiles {
    url: String,
    cache: PathBuf,
    agent: Agent,
    announce: Once,
}

impl TexFiles {
    pub(crate) fn from_environment() -> Result<Self, CliError> {
        let failed = |reason: &str| CliError::TexFiles {
            reason: reason.to_owned(),
        };
        let url = std::env::var(URL_ENV).unwrap_or_else(|_| DEFAULT_URL.to_owned());
        if url.is_empty() {
            return Err(failed(&format!(
                "{URL_ENV} is empty, so nothing is downloaded, and neither `--tex-dir` nor HLX_TEX_DIR \
                 names a folder with the TeX files"
            )));
        }
        let cache = cache_dir_from_environment()?;
        Ok(Self::new(&url, cache))
    }

    pub(crate) fn new(url: &str, cache: PathBuf) -> Self {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(provider)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let config = Agent::config_builder()
            .tls_config(tls)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(TIMEOUT))
            .user_agent(concat!("hlx/", env!("CARGO_PKG_VERSION")))
            .build();
        Self {
            url: url.trim_end_matches('/').to_owned(),
            cache,
            agent: config.new_agent(),
            announce: Once::new(),
        }
    }

    pub(crate) fn cache_dir(&self) -> &Path {
        &self.cache
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    fn resolve_target<'a>(&self, name: &'a str) -> Option<(bool, &'a str, PathBuf)> {
        let blob = name
            .strip_prefix("blobs/")
            .and_then(|name| name.strip_suffix(".gz"));
        // A new version of an engine does not take the place of the one that an older `hlx` uses.
        match (blob, checksum(name)) {
            (Some(hash), _) => Some((true, hash, self.cache.join(name))),
            (None, Some(hash)) => Some((false, hash, self.cache.join("files").join(hash))),
            (None, None) => None,
        }
    }

    fn download_url(&self, url: &str) -> io::Result<Option<Vec<u8>>> {
        let mut attempt = 1;
        loop {
            let result = self.agent.get(url).call().and_then(|mut response| {
                let body = response.body_mut().with_config().limit(MAX_SIZE);
                body.read_to_vec()
            });
            match result {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(ureq::Error::StatusCode(404)) => return Ok(None),
                // The server has answered, and would do so again.
                Err(error @ ureq::Error::StatusCode(400..500)) => return Err(other(error)),
                Err(error) if attempt == ATTEMPTS => return Err(other(error)),
                Err(_) => std::thread::sleep(Duration::from_millis(500) * attempt),
            }
            attempt += 1;
        }
    }

    fn download(&self, name: &str, hash: &str, is_blob: bool) -> io::Result<Option<Vec<u8>>> {
        self.announce.call_once(|| {
            eprintln!(
                "Downloading the LaTeX files that this document needs from {}. They are kept in {}.",
                self.url,
                self.cache.display()
            );
        });
        let urls = candidate_urls(&self.url, name, hash, is_blob);
        for url in &urls {
            match self.download_url(url)? {
                Some(bytes) => return Ok(Some(bytes)),
                None => continue,
            }
        }
        Ok(None)
    }

    fn read_with_stats(&self, name: &str) -> Result<(Option<Vec<u8>>, bool, u64), WasmTexError> {
        let Some((is_blob, hash, path)) = self.resolve_target(name) else {
            return Ok((None, false, 0));
        };
        let failed = |source| WasmTexError::BundleIo {
            path: path.clone(),
            source,
        };
        let no_download = |source| WasmTexError::BundleIo {
            path: PathBuf::from(format!("{}/{name}", self.url)),
            source,
        };
        match std::fs::read(&path) {
            Ok(bytes) => return Ok((Some(bytes), true, 0)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
        let Some(bytes) = self.download(name, hash, is_blob).map_err(no_download)? else {
            return Ok((None, false, 0));
        };
        let found = if is_blob {
            sha256(&unpack(&bytes).map_err(no_download)?)
        } else {
            sha256(&bytes)
        };
        if !found.starts_with(hash) {
            return Err(WasmTexError::BundleCorrupt {
                name: name.to_owned(),
                reason: format!(
                    "{} has another version of it; an update of hlx may help",
                    self.url
                ),
            });
        }
        let downloaded_len = bytes.len() as u64;
        // Without it, the document can still be typeset.
        if let Err(error) = keep(&path, &bytes) {
            eprintln!("warning: cannot write {}: {error}", path.display());
        }
        Ok((Some(bytes), false, downloaded_len))
    }

    /// Downloads all given files concurrently using a bounded worker pool.
    ///
    /// Already-cached files are skipped. Stops dispatching new work on the first error.
    pub(crate) fn fetch_all(&self, names: &[String]) -> Result<FetchSummary, WasmTexError> {
        let mut seen = HashSet::with_capacity(names.len());
        let mut work = Vec::new();
        let mut summary = FetchSummary::default();

        for name in names {
            if !seen.insert(name.as_str()) {
                continue;
            }
            let Some((_is_blob, _hash, path)) = self.resolve_target(name) else {
                summary.missing += 1;
                continue;
            };
            if path.is_file() {
                summary.already_cached += 1;
                continue;
            }
            work.push(name.as_str());
        }

        if work.is_empty() {
            return Ok(summary);
        }

        let worker_count = DOWNLOAD_WORKERS.min(work.len());
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let stats = Mutex::new(summary);
        let first_error: Mutex<Option<WasmTexError>> = Mutex::new(None);

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| {
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&name) = work.get(idx) else {
                            break;
                        };
                        match self.read_with_stats(name) {
                            Ok((Some(_), true, _)) => {
                                let mut s = stats.lock().unwrap_or_else(PoisonError::into_inner);
                                s.already_cached += 1;
                            }
                            Ok((Some(_), false, bytes)) => {
                                let mut s = stats.lock().unwrap_or_else(PoisonError::into_inner);
                                s.downloaded += 1;
                                s.bytes += bytes;
                            }
                            Ok((None, _, _)) => {
                                let mut s = stats.lock().unwrap_or_else(PoisonError::into_inner);
                                s.missing += 1;
                            }
                            Err(err) => {
                                stop.store(true, Ordering::Relaxed);
                                let mut slot =
                                    first_error.lock().unwrap_or_else(PoisonError::into_inner);
                                if slot.is_none() {
                                    *slot = Some(err);
                                }
                                break;
                            }
                        }
                    }
                });
            }
        });

        if let Some(err) = first_error
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
        {
            return Err(err);
        }
        Ok(stats.into_inner().unwrap_or_else(PoisonError::into_inner))
    }
}

impl BundleSource for TexFiles {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
        self.read_with_stats(name).map(|(bytes, _, _)| bytes)
    }

    fn location(&self) -> String {
        self.url.clone()
    }
}

/// Extracts all blob names (`"blobs": ["<hash>", ...]`) from `index.json` bytes without
/// pulling in `serde_json` as a direct dependency of `hlx-cli`.
pub(crate) fn parse_blob_names_from_index(bytes: &[u8]) -> Result<Vec<String>, CliError> {
    let text = std::str::from_utf8(bytes).map_err(|err| CliError::TexFiles {
        reason: format!("index.json is not valid UTF-8: {err}"),
    })?;
    let mut cursor = JsonCursor::new(text);
    cursor.skip_ws();
    cursor.expect_byte(b'{')?;
    loop {
        cursor.skip_ws();
        if cursor.peek() == Some(b'}') {
            return Err(CliError::TexFiles {
                reason: "index.json does not contain a `blobs` array".to_owned(),
            });
        }
        let key = cursor.read_string()?;
        cursor.skip_ws();
        cursor.expect_byte(b':')?;
        cursor.skip_ws();
        if key == "blobs" {
            let mut blobs = Vec::new();
            cursor.expect_byte(b'[')?;
            cursor.skip_ws();
            if cursor.peek() == Some(b']') {
                return Ok(blobs);
            }
            loop {
                cursor.skip_ws();
                let name = cursor.read_string()?;
                if !is_blob_name(&name) {
                    return Err(CliError::TexFiles {
                        reason: format!("index.json contains invalid blob name `{name}`"),
                    });
                }
                blobs.push(format!("blobs/{name}.gz"));
                cursor.skip_ws();
                match cursor.peek() {
                    Some(b',') => cursor.pos += 1,
                    Some(b']') => {
                        return Ok(blobs);
                    }
                    _ => {
                        return Err(CliError::TexFiles {
                            reason: "malformed `blobs` array in index.json".to_owned(),
                        });
                    }
                }
            }
        }
        cursor.skip_value()?;
        cursor.skip_ws();
        match cursor.peek() {
            Some(b',') => cursor.pos += 1,
            Some(b'}') => {
                return Err(CliError::TexFiles {
                    reason: "index.json does not contain a `blobs` array".to_owned(),
                });
            }
            _ => {
                return Err(CliError::TexFiles {
                    reason: "malformed object in index.json".to_owned(),
                });
            }
        }
    }
}

fn is_blob_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), CliError> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(CliError::TexFiles {
                reason: format!("malformed index.json: expected `{}`", expected as char),
            })
        }
    }

    fn read_string(&mut self) -> Result<String, CliError> {
        self.expect_byte(b'"')?;
        let start = self.pos;
        let mut escaped = false;
        while let Some(b) = self.peek() {
            self.pos += 1;
            if escaped {
                escaped = false;
                continue;
            }
            match b {
                b'\\' => escaped = true,
                b'"' => {
                    let slice =
                        self.bytes
                            .get(start..self.pos - 1)
                            .ok_or_else(|| CliError::TexFiles {
                                reason: "malformed string in index.json".to_owned(),
                            })?;
                    let raw = std::str::from_utf8(slice).map_err(|err| CliError::TexFiles {
                        reason: format!("invalid UTF-8 in index.json string: {err}"),
                    })?;
                    return Ok(raw.to_owned());
                }
                _ => {}
            }
        }
        Err(CliError::TexFiles {
            reason: "unterminated string in index.json".to_owned(),
        })
    }

    fn skip_value(&mut self) -> Result<(), CliError> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let _ = self.read_string()?;
                Ok(())
            }
            Some(b'{') => self.skip_delimited(b'{', b'}'),
            Some(b'[') => self.skip_delimited(b'[', b']'),
            Some(_) => {
                while let Some(b) = self.peek() {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                Ok(())
            }
            None => Err(CliError::TexFiles {
                reason: "unexpected end of index.json".to_owned(),
            }),
        }
    }

    fn skip_delimited(&mut self, open: u8, close: u8) -> Result<(), CliError> {
        self.expect_byte(open)?;
        let mut depth = 1usize;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    let _ = self.read_string()?;
                }
                c if c == open => {
                    depth += 1;
                    self.pos += 1;
                }
                c if c == close => {
                    depth -= 1;
                    self.pos += 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => self.pos += 1,
            }
        }
        Err(CliError::TexFiles {
            reason: "unterminated container in index.json".to_owned(),
        })
    }
}

fn other(error: ureq::Error) -> io::Error {
    match error {
        ureq::Error::Io(error) => error,
        error => io::Error::other(error),
    }
}

fn checksum(name: &str) -> Option<&'static str> {
    let mut entries = CHECKSUMS.lines().filter_map(|line| line.split_once("  "));
    entries.find_map(|(hash, file)| (file == name).then_some(hash))
}

fn sha256(bytes: &[u8]) -> String {
    let mut hash = String::new();
    for byte in Sha256::digest(bytes) {
        let _ = write!(hash, "{byte:02x}");
    }
    hash
}

fn unpack(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    GzDecoder::new(bytes).take(MAX_SIZE).read_to_end(&mut raw)?;
    Ok(raw)
}

/// Writes a file that is either whole or not there, also if another `hlx` writes it, too.
fn keep(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}", std::process::id()));
    let temporary = folder.join(name);
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    /// Answers each request with the next of `answers`: a status and a body.
    fn files(name: &str, answers: Vec<(u16, Vec<u8>)>) -> TexFiles {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/tex/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 4096];
                assert!(stream.read(&mut request).unwrap() > 0);
                let length = body.len();
                let head = format!(
                    "HTTP/1.1 {status} x\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let cache = std::env::temp_dir().join(format!("hlx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        TexFiles::new(&url, cache)
    }

    fn blob(contents: &[u8]) -> (String, Vec<u8>) {
        let mut packed = GzEncoder::new(Vec::new(), Compression::fast());
        packed.write_all(contents).unwrap();
        let name = format!("blobs/{}.gz", &sha256(contents)[..20]);
        (name, packed.finish().unwrap())
    }

    #[test]
    fn a_file_is_downloaded_once_also_if_the_server_stumbles() {
        let (name, packed) = blob(b"macros");
        let files = files("once", vec![(503, vec![]), (200, packed.clone())]);
        for _ in 0..2 {
            assert_eq!(files.read(&name).unwrap(), Some(packed.clone()));
        }
        std::fs::remove_dir_all(&files.cache).unwrap();
    }

    #[test]
    fn a_file_that_is_not_the_right_one_is_not_kept() {
        let (name, packed) = blob(b"macros");
        let wrong = blob(b"other").1;
        let answers = vec![(200, wrong), (200, b"<html>".to_vec()), (200, packed)];
        let files = files("wrong", answers);
        assert!(matches!(
            files.read(&name),
            Err(WasmTexError::BundleCorrupt { .. })
        ));
        let error = files.read("index.json").unwrap_err();
        assert!(error.to_string().contains("an update of hlx"), "{error}");
        assert!(!files.cache.exists());
        assert!(files.read(&name).unwrap().is_some());
        std::fs::remove_dir_all(&files.cache).unwrap();
    }

    #[test]
    fn files_that_do_not_exist_are_not_errors() {
        // Two 404s: first for `files/<hash>`, then for the legacy `<name>` fallback.
        let files = files("missing", vec![(404, vec![]), (404, vec![])]);
        assert!(files.read("index.json").unwrap().is_none());
        // This version does not know it, so it does not ask.
        assert!(files.read("other.wasm").unwrap().is_none());
    }

    #[test]
    fn candidate_urls_prefer_checksum_path_for_non_blobs() {
        assert_eq!(
            candidate_urls("https://example.com/tex/", "index.json", "abc123", false),
            vec![
                "https://example.com/tex/files/abc123",
                "https://example.com/tex/index.json",
            ]
        );
        assert_eq!(
            candidate_urls(
                "https://example.com/tex",
                "blobs/deadbeef.gz",
                "deadbeef",
                true
            ),
            vec!["https://example.com/tex/blobs/deadbeef.gz"]
        );
    }

    #[test]
    fn clear_cache_dir_removes_existing_and_ignores_missing() {
        let dir = std::env::temp_dir().join(format!("hlx-clear-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!clear_cache_dir(&dir).unwrap());
        std::fs::create_dir_all(dir.join("blobs")).unwrap();
        std::fs::write(dir.join("blobs/test.gz"), b"data").unwrap();
        assert!(clear_cache_dir(&dir).unwrap());
        assert!(!dir.exists());
    }

    #[test]
    fn parse_blob_names_from_index_validates_entries() {
        let json = br#"{
            "meta": {"version": 1, "note": "blobs"},
            "blobs": ["0123456789abcdef0123", "fedcba9876543210fedc"],
            "directories": {}
        }"#;
        assert_eq!(
            parse_blob_names_from_index(json).unwrap(),
            vec![
                "blobs/0123456789abcdef0123.gz",
                "blobs/fedcba9876543210fedc.gz",
            ]
        );

        let empty = br#"{"blobs": []}"#;
        assert!(parse_blob_names_from_index(empty).unwrap().is_empty());

        let missing = br#"{"directories": {}}"#;
        assert!(parse_blob_names_from_index(missing).is_err());

        let bad_name = br#"{"blobs": ["../escape"]}"#;
        assert!(parse_blob_names_from_index(bad_name).is_err());
    }

    #[test]
    fn fetch_all_downloads_blobs_in_parallel_and_skips_cached() {
        let items: Vec<(String, Vec<u8>)> = (0..6)
            .map(|i| blob(format!("payload-{i}").as_bytes()))
            .collect();
        let mut by_path = std::collections::HashMap::new();
        let mut names = Vec::new();
        for (name, packed) in &items {
            by_path.insert(format!("/tex/{name}"), packed.clone());
            names.push(name.clone());
        }
        // Duplicate an entry to confirm deduplication.
        names.push(items[0].0.clone());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/tex", listener.local_addr().unwrap());
        let expected_requests = items.len();
        let server = std::thread::spawn(move || {
            let mut served = 0;
            while served < expected_requests {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("");
                let (status, body) = match by_path.get(path) {
                    Some(b) => ("200 OK", b.as_slice()),
                    None => ("404 Not Found", &[][..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
                served += 1;
            }
        });

        let cache = std::env::temp_dir().join(format!("hlx-parallel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let tex_files = TexFiles::new(&url, cache.clone());

        let first = tex_files.fetch_all(&names).unwrap();
        assert_eq!(first.downloaded, items.len());
        assert_eq!(first.already_cached, 0);
        assert_eq!(first.missing, 0);
        assert!(first.bytes > 0);
        server.join().unwrap();

        let second = tex_files.fetch_all(&names).unwrap();
        assert_eq!(second.downloaded, 0);
        assert_eq!(second.already_cached, items.len());
        assert_eq!(second.missing, 0);

        std::fs::remove_dir_all(&cache).unwrap();
    }

    #[test]
    fn checksum_lookup_tries_versioned_path_first_then_legacy_name() {
        let index_hash = checksum("index.json").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/tex", listener.local_addr().unwrap());
        let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded_srv = Arc::clone(&recorded);
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                recorded_srv.lock().unwrap().push(path);
                let head =
                    "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                stream.write_all(head.as_bytes()).unwrap();
            }
        });
        let cache = std::env::temp_dir().join(format!("hlx-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let tex_files = TexFiles::new(&url, cache);
        assert!(tex_files.read("index.json").unwrap().is_none());
        server.join().unwrap();
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                format!("/tex/files/{index_hash}"),
                "/tex/index.json".to_owned()
            ]
        );
    }
}
