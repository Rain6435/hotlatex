//! TeX files that are downloaded when a document first needs them.

use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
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
        let cache = std::env::var_os(CACHE_ENV)
            .map(PathBuf::from)
            .or_else(|| Some(directories::BaseDirs::new()?.cache_dir().join("hotlatex")))
            .ok_or_else(|| failed("there is no folder for the downloaded TeX files"))?;
        Ok(Self::new(&url, cache))
    }

    fn new(url: &str, cache: PathBuf) -> Self {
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

    fn download(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        self.announce.call_once(|| {
            eprintln!(
                "Downloading the LaTeX files that this document needs from {}. They are kept in {}.",
                self.url,
                self.cache.display()
            );
        });
        let url = format!("{}/{name}", self.url);
        let mut attempt = 1;
        loop {
            let result = self.agent.get(&url).call().and_then(|mut response| {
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
}

impl BundleSource for TexFiles {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, WasmTexError> {
        let blob = name
            .strip_prefix("blobs/")
            .and_then(|name| name.strip_suffix(".gz"));
        // A new version of an engine does not take the place of the one that an older `hlx` uses.
        let (hash, path) = match (blob, checksum(name)) {
            (Some(hash), _) => (hash, self.cache.join(name)),
            (None, Some(hash)) => (hash, self.cache.join("files").join(hash)),
            (None, None) => return Ok(None),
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
            Ok(bytes) => return Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
        let Some(bytes) = self.download(name).map_err(no_download)? else {
            return Ok(None);
        };
        let found = match blob {
            Some(_) => sha256(&unpack(&bytes).map_err(no_download)?),
            None => sha256(&bytes),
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
        // Without it, the document can still be typeset.
        if let Err(error) = keep(&path, &bytes) {
            eprintln!("warning: cannot write {}: {error}", path.display());
        }
        Ok(Some(bytes))
    }

    fn location(&self) -> String {
        self.url.clone()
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
        let files = files("missing", vec![(404, vec![])]);
        assert!(files.read("index.json").unwrap().is_none());
        // This version does not know it, so it does not ask.
        assert!(files.read("other.wasm").unwrap().is_none());
    }
}
