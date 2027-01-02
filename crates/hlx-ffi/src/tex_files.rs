//! On-demand downloader for the WebAssembly TeX bundle (`tools/xetex-wasm`).
//!
//! Mirrors `hlx-cli`'s `tex_files` implementation and reuses its pinned SHA-256
//! manifest so C embedders get the same verified bundle versions.

use std::fmt::Write as _;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::time::Duration;

use flate2::read::GzDecoder;
use hlx_backend_wasmtex::{BundleSource, WasmTexError};
use sha2::{Digest, Sha256};
use ureq::Agent;

/// Default base URL for TeX bundle downloads when neither config nor `HLX_TEX_URL` sets one.
const DEFAULT_URL: &str = "https://hotlatex-demo.brosimo.workers.dev/tex";
/// Environment variable overriding the download URL (empty disables downloads).
const URL_ENV: &str = "HLX_TEX_URL";
/// Environment variable overriding the download cache directory.
const CACHE_ENV: &str = "HLX_TEX_CACHE";

/// Pinned SHA-256 checksums for engines, formats, and the bundle index.
const CHECKSUMS: &str = include_str!("../../hlx-cli/tex-files.txt");

/// Largest file accepted from the server or after gzip decompression.
const MAX_SIZE: u64 = 64 << 20;
const ATTEMPTS: u32 = 3;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(120);

/// Downloads TeX bundle files on demand, verifies SHA-256 checksums, and caches them on disk.
pub(crate) struct TexFiles {
    url: String,
    cache: PathBuf,
    agent: Agent,
    announce: Once,
}

impl TexFiles {
    pub(crate) fn from_options(
        url_override: Option<&str>,
        cache_override: Option<&Path>,
    ) -> Result<Self, String> {
        let url = match url_override {
            Some(u) => u.to_owned(),
            None => std::env::var(URL_ENV).unwrap_or_else(|_| DEFAULT_URL.to_owned()),
        };
        if url.is_empty() {
            return Err(format!(
                "TeX download URL is empty (neither `url` nor `{URL_ENV}` is set), and no `tex_dir` was provided"
            ));
        }

        let cache = match cache_override {
            Some(path) => path.to_path_buf(),
            None => std::env::var_os(CACHE_ENV)
                .map(PathBuf::from)
                .or_else(|| directories::BaseDirs::new().map(|d| d.cache_dir().join("hotlatex")))
                .ok_or_else(|| {
                    "no cache directory available for downloaded TeX files".to_owned()
                })?,
        };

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
            .user_agent(concat!("hlx-ffi/", env!("CARGO_PKG_VERSION")))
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
                Err(error @ ureq::Error::StatusCode(400..500)) => return Err(other_io(error)),
                Err(error) if attempt == ATTEMPTS => return Err(other_io(error)),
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
            .and_then(|n| n.strip_suffix(".gz"));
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
                    "{} has another version of it; an update of hotlatex may help",
                    self.url
                ),
            });
        }
        if let Err(error) = keep(&path, &bytes) {
            eprintln!("warning: cannot write {}: {error}", path.display());
        }
        Ok(Some(bytes))
    }

    fn location(&self) -> String {
        self.url.clone()
    }
}

fn other_io(error: ureq::Error) -> io::Error {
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

fn keep(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}", std::process::id()));
    let temporary = folder.join(name);
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}
