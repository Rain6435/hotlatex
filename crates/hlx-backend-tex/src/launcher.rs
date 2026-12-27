//! TeX worker binary discovery, launch specification, and timeout-bounded handshake adapter.

#![forbid(unsafe_code)]

#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use crate::backend::TexBridgeConfig;
use crate::error::TexBridgeError;
use crate::protocol::HandshakeMode;
#[cfg(unix)]
use crate::texpresso::TEXPRESSO_FD_ENV;

/// Default worker binary name searched on `PATH` and adjacent to the current executable.
pub const DEFAULT_WORKER_BINARY_NAME: &str = "texpresso-xetex";

/// Environment variable overriding automatic worker discovery.
pub const HLX_XETEX_BIN_ENV: &str = "HLX_XETEX_BIN";

/// Resolved command-line arguments and environment variables prepared for spawning a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLaunchSpec {
    /// Resolved executable path.
    pub binary: PathBuf,
    /// Arguments passed to the worker executable.
    pub args: Vec<String>,
    /// Clean TeX + user environment variables passed to the worker executable.
    pub env: Vec<(String, String)>,
}

/// Live launched worker process returned by [`WorkerLauncher::launch`].
#[cfg(unix)]
#[derive(Debug)]
pub struct LaunchedWorker {
    /// OS process ID of the launched root worker.
    pub pid: u32,
    /// Connected Unix IPC socket stream after successful handshake.
    pub stream: UnixStream,
    /// Resolved executable path that was spawned.
    pub binary_path: PathBuf,
}

/// Discovers, configures, and launches checkpointable XeTeX/Tectonic worker binaries.
#[derive(Debug, Default, Clone, Copy)]
pub struct WorkerLauncher;

impl WorkerLauncher {
    /// Discovers the TeX worker binary according to `config`:
    /// 1. Explicit `config.worker_binary` (if `Some`),
    /// 2. `HLX_XETEX_BIN` environment variable,
    /// 3. `texpresso-xetex` on `PATH`,
    /// 4. Sibling `texpresso-xetex` next to `std::env::current_exe()`.
    pub fn discover_binary(config: &TexBridgeConfig) -> Result<PathBuf, TexBridgeError> {
        let env_bin = std::env::var_os(HLX_XETEX_BIN_ENV);
        let path_var = std::env::var_os("PATH");
        let exe_path = std::env::current_exe().ok();
        Self::discover_binary_with_env(
            config,
            env_bin.as_deref(),
            path_var.as_deref(),
            exe_path.as_deref(),
        )
    }

    /// Deterministic discovery variant accepting explicit `HLX_XETEX_BIN`, `PATH`, and current
    /// executable path values.
    pub fn discover_binary_with_env(
        config: &TexBridgeConfig,
        hlx_xetex_bin: Option<&std::ffi::OsStr>,
        path_var: Option<&std::ffi::OsStr>,
        current_exe: Option<&Path>,
    ) -> Result<PathBuf, TexBridgeError> {
        let mut searched_paths = Vec::new();

        if let Some(explicit) = &config.worker_binary {
            if let Some(found) =
                resolve_candidate(explicit, true, path_var, current_exe, &mut searched_paths)
            {
                return Ok(found);
            }
            return Err(TexBridgeError::WorkerNotFound { searched_paths });
        }

        if let Some(env_val) = hlx_xetex_bin
            && !env_val.is_empty()
        {
            let env_path = PathBuf::from(env_val);
            if let Some(found) =
                resolve_candidate(&env_path, false, path_var, current_exe, &mut searched_paths)
            {
                return Ok(found);
            }
        }

        if let Some(found) =
            search_path_for_binary(DEFAULT_WORKER_BINARY_NAME, path_var, &mut searched_paths)
        {
            return Ok(found);
        }

        if let Some(found) =
            search_sibling_binary(DEFAULT_WORKER_BINARY_NAME, current_exe, &mut searched_paths)
        {
            return Ok(found);
        }

        Err(TexBridgeError::WorkerNotFound { searched_paths })
    }

    /// Builds deterministic CLI arguments and clean TeX environment variables from `config`.
    ///
    /// TeXpresso workers reject the usual TeX options and take the path of the root document.
    #[must_use]
    pub fn build_launch_spec(
        binary: PathBuf,
        config: &TexBridgeConfig,
        root_path: &str,
    ) -> WorkerLaunchSpec {
        let texpresso = config.handshake_mode == HandshakeMode::TeXpresso;
        let mut args = Vec::new();
        if !texpresso
            && config.non_interactive
            && !config
                .worker_args
                .iter()
                .any(|a| a.starts_with("-interaction"))
        {
            args.push("-interaction=nonstopmode".to_owned());
        }
        if !texpresso
            && config.synctex
            && !config.worker_args.iter().any(|a| a.starts_with("-synctex"))
        {
            args.push("-synctex=1".to_owned());
        }
        args.extend(config.worker_args.iter().cloned());
        if texpresso {
            args.push("-texpresso".to_owned());
            args.push(if root_path.starts_with('-') {
                format!("./{root_path}")
            } else {
                root_path.to_owned()
            });
        }

        let mut env = Vec::new();
        if !config.tex_inputs.is_empty()
            && let Some(joined) = join_tex_search_paths(&config.tex_inputs, true)
        {
            env.push(("TEXINPUTS".to_owned(), joined));
        }
        if !config.fmt_search_paths.is_empty()
            && let Some(joined) = join_tex_search_paths(&config.fmt_search_paths, true)
        {
            env.push(("TEXFORMATS".to_owned(), joined));
        }
        if let Some(cnf) = &config.texmf_cnf {
            env.push(("TEXMFCNF".to_owned(), cnf.to_string_lossy().into_owned()));
        }
        for (k, v) in &config.worker_env {
            env.push((k.clone(), v.clone()));
        }

        WorkerLaunchSpec { binary, args, env }
    }

    /// Discovers, spawns, and handshakes a worker compiling `root_path`, reaping the child on any
    /// startup or handshake failure so zero zombie processes are ever left behind.
    #[cfg(unix)]
    pub fn launch(
        config: &TexBridgeConfig,
        root_path: &str,
    ) -> Result<LaunchedWorker, TexBridgeError> {
        let binary = Self::discover_binary(config)?;
        let spec = Self::build_launch_spec(binary, config, root_path);
        let ipc_env_var = match config.handshake_mode {
            HandshakeMode::TeXpresso => TEXPRESSO_FD_ENV,
            HandshakeMode::HlxTex => &config.ipc_env_var,
        };

        let (pid, mut stream) = crate::unix_ipc::spawn_worker_with_socket(
            &spec.binary,
            &spec.args,
            &spec.env,
            ipc_env_var,
        )?;

        if let Err(err) = crate::unix_ipc::server_handshake_with_timeout(
            &mut stream,
            config.handshake_mode,
            config.handshake_timeout,
        ) {
            drop(stream);
            let _ = crate::unix_ipc::terminate_and_reap(pid, true, config.termination_grace_period);
            return Err(err);
        }

        Ok(LaunchedWorker {
            pid,
            stream,
            binary_path: spec.binary,
        })
    }
}

fn resolve_candidate(
    candidate: &Path,
    allow_sibling_on_bare: bool,
    path_var: Option<&std::ffi::OsStr>,
    current_exe: Option<&Path>,
    searched_paths: &mut Vec<PathBuf>,
) -> Option<PathBuf> {
    if candidate.as_os_str().is_empty() {
        return None;
    }

    let has_dir_component = candidate.is_absolute() || candidate.components().count() > 1;
    if has_dir_component {
        searched_paths.push(candidate.to_path_buf());
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
        return None;
    }

    let name = candidate.to_string_lossy();
    if let Some(found) = search_path_for_binary(&name, path_var, searched_paths) {
        return Some(found);
    }
    if allow_sibling_on_bare
        && let Some(found) = search_sibling_binary(&name, current_exe, searched_paths)
    {
        return Some(found);
    }
    None
}

fn search_path_for_binary(
    name: &str,
    path_var: Option<&std::ffi::OsStr>,
    searched_paths: &mut Vec<PathBuf>,
) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(path_var) {
        let cand = dir.join(name);
        searched_paths.push(cand.clone());
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

fn search_sibling_binary(
    name: &str,
    current_exe: Option<&Path>,
    searched_paths: &mut Vec<PathBuf>,
) -> Option<PathBuf> {
    let exe = current_exe?;
    let parent = exe.parent()?;
    let cand = parent.join(name);
    searched_paths.push(cand.clone());
    if is_executable_file(&cand) {
        return Some(cand);
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn join_tex_search_paths(paths: &[PathBuf], trailing_sep: bool) -> Option<String> {
    let joined = std::env::join_paths(paths).ok()?;
    let mut s = joined.to_string_lossy().into_owned();
    if trailing_sep && !s.is_empty() {
        #[cfg(unix)]
        s.push(':');
        #[cfg(windows)]
        s.push(';');
    }
    Some(s)
}
