//! Functions of WASI for programs that open files by folder, as Python does. The engines have simpler
//! ones instead.

use std::time::Instant;

use wasmtime::{Caller, Linker};

use crate::host::{self, HostState, WASI};
use crate::project::resolve_path;

const SUCCESS: i32 = 0;
const EBADF: i32 = 8;
const ENOENT: i32 = 44;

/// Kinds of files.
const CHARACTER_DEVICE: u8 = 2;
const DIRECTORY: u8 = 3;
const REGULAR_FILE: u8 = 4;

/// Flags of `path_open`.
const CREATE: i32 = 1;
const TRUNCATE: i32 = 8;
const APPEND: i32 = 1;

/// Longest path that a program may ask for.
const MAX_PATH: i32 = 4096;
/// Most random bytes for one call.
const MAX_RANDOM: i32 = 1 << 16;

type Result<T, E = wasmtime::Error> = std::result::Result<T, E>;

pub(crate) fn add_functions(linker: &mut Linker<HostState>) -> Result<()> {
    linker.func_wrap(WASI, "fd_prestat_get", fd_prestat_get)?;
    linker.func_wrap(WASI, "fd_prestat_dir_name", fd_prestat_dir_name)?;
    linker.func_wrap(WASI, "path_open", path_open)?;
    linker.func_wrap(WASI, "path_filestat_get", path_filestat_get)?;
    linker.func_wrap(WASI, "fd_filestat_get", fd_filestat_get)?;
    linker.func_wrap(WASI, "fd_fdstat_get", fd_fdstat_get)?;
    linker.func_wrap(WASI, "fd_tell", fd_tell)?;
    linker.func_wrap(WASI, "random_get", random_get)?;
    Ok(())
}

fn is_root(state: &HostState, fd: i32) -> bool {
    state.descriptor(fd).is_some_and(|(path, _)| path == "/")
}

/// Describes a folder that is open from the start.
fn fd_prestat_get(mut caller: Caller<'_, HostState>, fd: i32, out: i32) -> Result<i32> {
    if !is_root(caller.data(), fd) {
        return Ok(EBADF);
    }
    // A folder, and the length of its name.
    let description = [0u32.to_le_bytes(), 1u32.to_le_bytes()].concat();
    host::write(&mut caller, out, &description)?;
    Ok(SUCCESS)
}

fn fd_prestat_dir_name(
    mut caller: Caller<'_, HostState>,
    fd: i32,
    name: i32,
    length: i32,
) -> Result<i32> {
    if !is_root(caller.data(), fd) || length < 1 {
        return Ok(EBADF);
    }
    host::write(&mut caller, name, b"/")?;
    Ok(SUCCESS)
}

/// Reads a path that is relative to the open folder `fd`.
fn path_at(
    caller: &mut Caller<'_, HostState>,
    fd: i32,
    name: i32,
    length: i32,
) -> Result<Option<String>> {
    if !is_root(caller.data(), fd) {
        return Ok(None);
    }
    if !(0..=MAX_PATH).contains(&length) {
        return Err(host::protocol_error("a file name is too long"));
    }
    let memory = host::memory(caller)?;
    let bytes = host::slice(
        memory.data(&*caller),
        name.cast_unsigned(),
        length.cast_unsigned(),
    )?;
    let name = String::from_utf8_lossy(bytes);
    Ok(Some(resolve_path(&format!("/{name}"))))
}

#[expect(clippy::too_many_arguments, reason = "WASI has it so")]
fn path_open(
    mut caller: Caller<'_, HostState>,
    folder: i32,
    _follow: i32,
    name: i32,
    length: i32,
    flags: i32,
    _rights: i64,
    _inherited_rights: i64,
    mode: i32,
    out: i32,
) -> Result<i32> {
    let Some(path) = path_at(&mut caller, folder, name, length)? else {
        return Ok(EBADF);
    };
    let writes = flags & (CREATE | TRUNCATE) != 0;
    let state = caller.data_mut();
    if writes {
        // The result of the next job.
        state.watchdog.progress(Instant::now());
    }
    let fd = state.open(&path, writes, mode & APPEND != 0)?;
    if fd < 0 {
        return Ok(-fd);
    }
    host::write(&mut caller, out, &fd.to_le_bytes())?;
    Ok(SUCCESS)
}

fn write_filestat(
    caller: &mut Caller<'_, HostState>,
    out: i32,
    kind: u8,
    size: usize,
) -> Result<i32> {
    let mut status = [0u8; 64];
    status[16] = kind;
    // One name.
    status[24] = 1;
    status[32..40].copy_from_slice(&u64::try_from(size).unwrap_or(u64::MAX).to_le_bytes());
    host::write(caller, out, &status)?;
    Ok(SUCCESS)
}

fn path_filestat_get(
    mut caller: Caller<'_, HostState>,
    folder: i32,
    _follow: i32,
    name: i32,
    length: i32,
    out: i32,
) -> Result<i32> {
    let Some(path) = path_at(&mut caller, folder, name, length)? else {
        return Ok(EBADF);
    };
    if path == "/" {
        return write_filestat(&mut caller, out, DIRECTORY, 0);
    }
    let state = caller.data_mut();
    let (kind, size) = state.stat(&path)?;
    let size = state.cache.get(&path).map_or(size, |bytes| bytes.len());
    match kind {
        0 => Ok(ENOENT),
        1 => write_filestat(&mut caller, out, REGULAR_FILE, size),
        _ => write_filestat(&mut caller, out, DIRECTORY, 0),
    }
}

/// Returns the kind of an open file.
fn kind(state: &HostState, fd: i32) -> Option<u8> {
    match state.descriptor(fd) {
        Some(("/", _)) => Some(DIRECTORY),
        Some(_) => Some(REGULAR_FILE),
        None => (0..3).contains(&fd).then_some(CHARACTER_DEVICE),
    }
}

fn fd_filestat_get(mut caller: Caller<'_, HostState>, fd: i32, out: i32) -> Result<i32> {
    let Some(kind) = kind(caller.data(), fd) else {
        return Ok(EBADF);
    };
    let size = caller.data().size(fd)?.unwrap_or(0);
    write_filestat(&mut caller, out, kind, size)
}

fn fd_fdstat_get(mut caller: Caller<'_, HostState>, fd: i32, out: i32) -> Result<i32> {
    let Some(kind) = kind(caller.data(), fd) else {
        return Ok(EBADF);
    };
    let mut status = [0u8; 24];
    status[0] = kind;
    // All rights, for the file and for those in it.
    status[8..].fill(0xff);
    host::write(&mut caller, out, &status)?;
    Ok(SUCCESS)
}

fn fd_tell(mut caller: Caller<'_, HostState>, fd: i32, out: i32) -> Result<i32> {
    let Some((_, position)) = caller.data().descriptor(fd) else {
        return Ok(EBADF);
    };
    let position = u64::try_from(position).unwrap_or(u64::MAX);
    host::write(&mut caller, out, &position.to_le_bytes())?;
    Ok(SUCCESS)
}

/// Gives the same bytes every time, so that equal input leads to equal output.
fn random_get(mut caller: Caller<'_, HostState>, address: i32, length: i32) -> Result<i32> {
    if !(0..=MAX_RANDOM).contains(&length) {
        return Err(host::protocol_error("it asks for too many random bytes"));
    }
    let bytes: Vec<u8> = (0..length).map(|index| index.to_le_bytes()[0]).collect();
    host::write(&mut caller, address, &bytes)?;
    Ok(SUCCESS)
}
