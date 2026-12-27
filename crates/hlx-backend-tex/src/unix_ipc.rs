//! Minimal Unix syscall wrappers for `SCM_RIGHTS` FD passing, `fork()`, child reaper, and
//! `PR_SET_PDEATHSIG`.
//!
//! All `unsafe` blocks in `hlx-backend-tex` are confined strictly to this module.

use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::mem::{self, MaybeUninit};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr;
use std::time::{Duration, Instant};

use crate::error::TexBridgeError;
use crate::protocol::{ClientMessage, HandshakeMode, read_client_message_body};

/// Outcome of a POSIX `fork()` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForkOutcome {
    /// Returned in the parent process with the newly created child PID.
    Parent(u32),
    /// Returned in the newly forked child process.
    Child,
}

/// Spawns `binary` connected to the host over a fresh Unix domain socketpair.
///
/// The child receives the raw numeric socket FD in `ipc_env_var` with `FD_CLOEXEC` cleared. On
/// Linux, `PR_SET_PDEATHSIG(SIGTERM)` is installed in `pre_exec` so the worker terminates if the
/// host process exits unexpectedly.
pub fn spawn_worker_with_socket(
    binary: &Path,
    args: &[String],
    env: &[(String, String)],
    ipc_env_var: &str,
) -> Result<(u32, UnixStream), TexBridgeError> {
    let (host_stream, worker_stream) = UnixStream::pair()?;
    let worker_fd = worker_stream.as_raw_fd();
    #[cfg(target_os = "linux")]
    let parent_pid = current_pid();

    let mut cmd = Command::new(binary);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env(ipc_env_var, worker_fd.to_string());
    for (k, v) in env {
        cmd.env(k, v);
    }

    // SAFETY: The `pre_exec` closure runs between `fork()` and `exec()` and invokes only
    // async-signal-safe syscalls (`prctl`, `getppid`, `fcntl`, `_exit`), capturing only plain
    // integer file descriptor/PID values by copy.
    unsafe {
        cmd.pre_exec(move || {
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // Guard against the host exiting in the window between fork() and prctl().
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
            }
            if libc::fcntl(worker_fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|err| TexBridgeError::WorkerSpawn(format!("{}: {err}", binary.display())))?;
    let pid = child.id();
    drop(worker_stream);
    drop(child);

    Ok((pid, host_stream))
}

/// Performs the server-side IPC handshake on `stream` enforcing `timeout`.
pub fn server_handshake_with_timeout(
    stream: &mut UnixStream,
    mode: HandshakeMode,
    timeout: Duration,
) -> Result<(), TexBridgeError> {
    let effective_timeout = timeout.max(Duration::from_millis(1));
    let deadline = Instant::now() + effective_timeout;
    let send = mode.server_magic();
    let expected = mode.client_magic();

    stream.set_write_timeout(Some(effective_timeout))?;
    stream
        .write_all(send)
        .map_err(|err| TexBridgeError::WorkerHandshakeFailed {
            reason: format!("failed sending server handshake magic: {err}"),
        })?;
    stream
        .flush()
        .map_err(|err| TexBridgeError::WorkerHandshakeFailed {
            reason: format!("failed flushing server handshake magic: {err}"),
        })?;

    let mut actual = vec![0u8; expected.len()];
    let mut filled = 0usize;
    let raw_fd = stream.as_raw_fd();

    while filled < actual.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err(TexBridgeError::WorkerHandshakeFailed {
                reason: format!(
                    "timed out after {} ms waiting for worker handshake",
                    timeout.as_millis()
                ),
            });
        }
        let remaining_ms = deadline
            .saturating_duration_since(now)
            .as_millis()
            .min(i32::MAX as u128) as i32;
        let timeout_ms = remaining_ms.max(1);

        let mut pfd = libc::pollfd {
            fd: raw_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to valid stack storage for one `pollfd` describing live `raw_fd`.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(TexBridgeError::WorkerHandshakeFailed {
                reason: format!("poll failed during worker handshake: {err}"),
            });
        }
        if rc == 0 {
            return Err(TexBridgeError::WorkerHandshakeFailed {
                reason: format!(
                    "timed out after {} ms waiting for worker handshake",
                    timeout.as_millis()
                ),
            });
        }

        let n = stream.read(&mut actual[filled..]).map_err(|err| {
            TexBridgeError::WorkerHandshakeFailed {
                reason: format!("error reading worker handshake: {err}"),
            }
        })?;
        if n == 0 {
            return Err(TexBridgeError::WorkerHandshakeFailed {
                reason: "worker closed IPC socket before completing handshake".to_owned(),
            });
        }
        filled += n;
    }

    stream.set_write_timeout(None)?;
    stream.set_read_timeout(None)?;

    if actual.as_slice() != expected {
        return Err(TexBridgeError::WorkerHandshakeFailed {
            reason: format!(
                "protocol handshake mismatch: expected `{}`, got `{}`",
                String::from_utf8_lossy(expected),
                String::from_utf8_lossy(&actual),
            ),
        });
    }

    Ok(())
}

/// Returns the current process ID as `libc::pid_t`.
#[cfg(target_os = "linux")]
fn current_pid() -> libc::pid_t {
    // SAFETY: `getpid` takes no arguments and always succeeds.
    unsafe { libc::getpid() }
}

/// Sends `payload` alongside an ancillary Unix file descriptor using `SCM_RIGHTS`.
pub fn send_bytes_with_fd(sock: &UnixStream, payload: &[u8], fd: RawFd) -> io::Result<()> {
    let iov = libc::iovec {
        iov_base: payload.as_ptr().cast_mut().cast::<libc::c_void>(),
        iov_len: payload.len(),
    };

    let fd_size = mem::size_of::<RawFd>();
    // SAFETY: `CMSG_SPACE` is a pure integer size calculation for one `RawFd`.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_size as u32) as usize };
    let align = mem::align_of::<libc::cmsghdr>();
    let word_count = cmsg_space.div_ceil(align);
    let mut cmsg_buf = vec![0usize; word_count];

    let mut msg: libc::msghdr =
        // SAFETY: `msghdr` is a plain C struct where all-zeroes is a valid initial state.
        unsafe { mem::zeroed() };
    msg.msg_iov = (&raw const iov).cast_mut();
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = cmsg_space as _;

    // SAFETY: `msg_control` is properly aligned to `align_of::<libc::cmsghdr>()` and sized by
    // `CMSG_SPACE(size_of::<RawFd>())`.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        if cmsg.is_null() {
            return Err(io::Error::other("CMSG_FIRSTHDR returned null"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_size as u32) as _;
        ptr::copy_nonoverlapping((&raw const fd).cast::<u8>(), libc::CMSG_DATA(cmsg), fd_size);
    }

    let raw_sock = sock.as_raw_fd();
    loop {
        // SAFETY: `raw_sock` is a live Unix stream FD owned by `sock`, and `msg` points to live
        // stack/heap buffers for the duration of the syscall.
        let sent = unsafe { libc::sendmsg(raw_sock, &raw const msg, 0) };
        if sent < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if (sent as usize) != payload.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short sendmsg while sending SCM_RIGHTS frame",
            ));
        }
        return Ok(());
    }
}

/// Receives up to `buf.len()` bytes and an optional `SCM_RIGHTS` file descriptor from `sock`.
pub fn recv_bytes_with_fd(
    sock: &UnixStream,
    buf: &mut [u8],
) -> io::Result<(usize, Option<OwnedFd>)> {
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr().cast::<libc::c_void>(),
        iov_len: buf.len(),
    };

    let fd_size = mem::size_of::<RawFd>();
    // SAFETY: `CMSG_SPACE` is a pure integer size calculation for one `RawFd`.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_size as u32) as usize };
    let align = mem::align_of::<libc::cmsghdr>();
    let word_count = cmsg_space.div_ceil(align);
    let mut cmsg_buf = vec![0usize; word_count];

    let mut msg: libc::msghdr =
        // SAFETY: `msghdr` is a plain C struct where all-zeroes is a valid initial state.
        unsafe { mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast::<libc::c_void>();
    msg.msg_controllen = cmsg_space as _;

    #[cfg(target_os = "linux")]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = 0;

    let raw_sock = sock.as_raw_fd();
    let n = loop {
        // SAFETY: `raw_sock` is a live Unix stream FD owned by `sock`, and `msg` points to live
        // writable buffers for the duration of the syscall.
        let rc = unsafe { libc::recvmsg(raw_sock, &raw mut msg, flags) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        break rc as usize;
    };

    let mut received_fd: Option<OwnedFd> = None;
    let mut extra_fds: Vec<OwnedFd> = Vec::new();
    // SAFETY: `msg` was populated by a successful `recvmsg` call using our aligned `cmsg_buf`.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let data_len =
                    ((*cmsg).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                let count = data_len / fd_size;
                let data_ptr = libc::CMSG_DATA(cmsg);
                for i in 0..count {
                    let mut fd: RawFd = -1;
                    ptr::copy_nonoverlapping(
                        data_ptr.add(i * fd_size),
                        (&raw mut fd).cast::<u8>(),
                        fd_size,
                    );
                    if fd >= 0 {
                        #[cfg(not(target_os = "linux"))]
                        {
                            let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                        }
                        let owned = OwnedFd::from_raw_fd(fd);
                        if received_fd.is_none() {
                            received_fd = Some(owned);
                        } else {
                            extra_fds.push(owned);
                        }
                    }
                }
            }
            cmsg = libc::CMSG_NXTHDR(&raw const msg, cmsg);
        }
    }
    drop(extra_fds);

    Ok((n, received_fd))
}

/// Sends a `CHLD` control message together with the forked child's socket FD via `SCM_RIGHTS`.
pub fn send_chld_unix(sock: &UnixStream, pid: u32, child_fd: RawFd) -> Result<(), TexBridgeError> {
    let mut payload = [0u8; 8];
    payload[0..4].copy_from_slice(b"CHLD");
    payload[4..8].copy_from_slice(&pid.to_le_bytes());
    send_bytes_with_fd(sock, &payload, child_fd)?;
    Ok(())
}

/// Reads a single [`ClientMessage`] directly from a `UnixStream` without buffering so ancillary
/// `SCM_RIGHTS` file descriptors are never lost.
///
/// Returns `Ok(None)` on clean EOF at a message boundary.
pub fn read_client_frame_unix(
    sock: &mut UnixStream,
) -> Result<Option<(ClientMessage, Option<UnixStream>)>, TexBridgeError> {
    let mut tag = [0u8; 4];
    let mut filled = 0usize;
    let mut received_fd: Option<OwnedFd> = None;

    while filled < 4 {
        let (n, fd) = recv_bytes_with_fd(sock, &mut tag[filled..])?;
        if let Some(new_fd) = fd {
            received_fd = Some(new_fd);
        }
        if n == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(TexBridgeError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated message tag on Unix socket",
            )));
        }
        filled += n;
    }

    if &tag == b"CHLD" {
        let mut pid_bytes = [0u8; 4];
        let mut pid_filled = 0usize;
        while pid_filled < 4 {
            let (n, fd) = recv_bytes_with_fd(sock, &mut pid_bytes[pid_filled..])?;
            if let Some(new_fd) = fd {
                received_fd = Some(new_fd);
            }
            if n == 0 {
                return Err(TexBridgeError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated CHLD pid on Unix socket",
                )));
            }
            pid_filled += n;
        }
        let pid = u32::from_le_bytes(pid_bytes);
        let child_stream = received_fd.map(UnixStream::from);
        return Ok(Some((ClientMessage::Child { pid }, child_stream)));
    }

    let msg = read_client_message_body(&tag, sock)?;
    Ok(Some((msg, None)))
}

/// Converts a raw numeric FD from an environment variable into a [`UnixStream`].
pub fn adopt_unix_stream_from_fd(raw_fd: RawFd) -> Result<UnixStream, TexBridgeError> {
    if raw_fd < 0 {
        return Err(TexBridgeError::Protocol(format!(
            "invalid IPC file descriptor: {raw_fd}"
        )));
    }
    // SAFETY: Caller asserts `raw_fd` is an open inherited Unix domain socket owned exclusively by
    // this process (passed from parent via `spawn_worker_with_socket`).
    let stream = unsafe { UnixStream::from_raw_fd(raw_fd) };
    Ok(stream)
}

/// Reconstructs a `UnixStream::pair()` returning both ends for worker-side `fork()` IPC.
pub fn unix_socket_pair() -> io::Result<(UnixStream, UnixStream)> {
    UnixStream::pair()
}

/// Calls POSIX `fork()`, returning [`ForkOutcome::Parent`] or [`ForkOutcome::Child`].
pub fn fork_process() -> io::Result<ForkOutcome> {
    // SAFETY: `fork()` is invoked by single-threaded mock worker processes before spawning any
    // threads. Callers must ensure process state is fork-safe.
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        Err(io::Error::last_os_error())
    } else if pid == 0 {
        Ok(ForkOutcome::Child)
    } else {
        Ok(ForkOutcome::Parent(pid as u32))
    }
}

/// On Linux, configures the kernel to deliver `SIGTERM` to the current process when its parent
/// exits.
pub fn set_pdeathsig_sigterm() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `PR_SET_PDEATHSIG` takes a valid signal constant (`SIGTERM`) and zero padding.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Async-signal-safe `SIGCHLD` handler that reaps terminated child snapshots.
extern "C" fn sigchld_reaper(_sig: libc::c_int) {
    // SAFETY: `waitpid` is async-signal-safe per POSIX.1-2008. Looping with `WNOHANG` prevents
    // zombie accumulation in worker parent processes.
    unsafe {
        let mut status: libc::c_int = 0;
        while libc::waitpid(-1, &raw mut status, libc::WNOHANG) > 0 {}
    }
}

/// Installs an async-signal-safe `SIGCHLD` reaper so forked worker grandchildren are never left
/// as zombies.
pub fn install_sigchld_reaper() -> io::Result<()> {
    let mut act: libc::sigaction =
        // SAFETY: `sigaction` is a C struct where zero initialization is valid prior to setup.
        unsafe { mem::zeroed() };
    act.sa_sigaction = sigchld_reaper as *const () as usize;
    act.sa_flags = libc::SA_RESTART | libc::SA_NOCLDSTOP;
    // SAFETY: `sigemptyset` initializes `act.sa_mask` properly before passing to `sigaction`.
    unsafe {
        if libc::sigemptyset(&raw mut act.sa_mask) != 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::sigaction(libc::SIGCHLD, &raw const act, ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Sends `SIGTERM` to `pid`, waits up to `grace` for exit, escalates to `SIGKILL` if needed, and
/// reaps direct children via `waitpid` to prevent zombies.
pub fn terminate_and_reap(pid: u32, is_direct_child: bool, grace: Duration) -> io::Result<()> {
    let c_pid = pid as libc::pid_t;
    if c_pid <= 0 {
        return Ok(());
    }

    if let Err(err) = send_signal(c_pid, libc::SIGTERM) {
        if err.raw_os_error() == Some(libc::ESRCH) {
            if is_direct_child {
                let _ = waitpid_nohang(c_pid);
            }
            return Ok(());
        }
        return Err(err);
    }

    let deadline = Instant::now() + grace;
    let mut escalated = false;

    loop {
        if is_direct_child {
            match waitpid_nohang(c_pid) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(err) if err.raw_os_error() == Some(libc::ECHILD) => return Ok(()),
                Err(err) => return Err(err),
            }
        } else {
            // Try waitpid first in case this snapshot happens to be a direct child.
            match waitpid_nohang(c_pid) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(err) if err.raw_os_error() == Some(libc::ECHILD) => {
                    if !is_process_alive(pid) || is_zombie_process(pid) {
                        return Ok(());
                    }
                }
                Err(err) => return Err(err),
            }
        }

        if Instant::now() >= deadline {
            if !escalated {
                escalated = true;
                match send_signal(c_pid, libc::SIGKILL) {
                    Ok(()) => {}
                    Err(err) if err.raw_os_error() == Some(libc::ESRCH) => return Ok(()),
                    Err(err) => return Err(err),
                }
                if is_direct_child {
                    let _ = waitpid_blocking(c_pid);
                    return Ok(());
                }
            } else {
                // Avoid looping indefinitely if the kernel is briefly reaping a grandchild.
                return Ok(());
            }
        }

        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Performs a non-blocking reap attempt for `pid`, returning `Ok(true)` if the child was reaped.
pub fn try_reap_child(pid: u32) -> io::Result<bool> {
    let c_pid = pid as libc::pid_t;
    if c_pid <= 0 {
        return Ok(true);
    }
    waitpid_nohang(c_pid)
}

/// Returns `true` if `pid` currently exists in the process table (excluding zombies on Linux).
#[must_use]
pub fn is_process_alive(pid: u32) -> bool {
    let c_pid = pid as libc::pid_t;
    if c_pid <= 0 {
        return false;
    }
    if is_zombie_process(pid) {
        return false;
    }
    // SAFETY: Signal `0` performs only existence/permission checks without signaling the process.
    let rc = unsafe { libc::kill(c_pid, 0) };
    if rc == 0 {
        true
    } else {
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// Returns `true` if `pid` is currently in the zombie (`Z`) state on Linux.
#[must_use]
pub fn is_zombie_process(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        let Ok(contents) = std::fs::read_to_string(stat_path) else {
            return false;
        };
        let Some(after_comm) = contents.rsplit_once(") ").map(|(_, rest)| rest) else {
            return false;
        };
        after_comm.starts_with('Z')
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

/// Parses a Unix path from raw bytes using `OsStrExt`.
#[allow(dead_code)]
pub fn os_str_from_bytes(bytes: &[u8]) -> &OsStr {
    OsStr::from_bytes(bytes)
}

/// Returns the parent PID of the calling process.
pub fn parent_pid() -> u32 {
    // SAFETY: `getppid` takes no arguments and always succeeds.
    unsafe { libc::getppid() as u32 }
}

/// Terminates the current child process immediately without flushing parent stdio buffers.
pub fn exit_child_immediately(code: i32) -> ! {
    // SAFETY: `_exit` terminates the calling process immediately.
    unsafe { libc::_exit(code) }
}

fn send_signal(pid: libc::pid_t, sig: libc::c_int) -> io::Result<()> {
    // SAFETY: Caller supplies a positive PID and valid POSIX signal number.
    let rc = unsafe { libc::kill(pid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn waitpid_nohang(pid: libc::pid_t) -> io::Result<bool> {
    let mut status: MaybeUninit<libc::c_int> = MaybeUninit::uninit();
    loop {
        // SAFETY: `status` points to valid stack storage for one `c_int`.
        let rc = unsafe { libc::waitpid(pid, status.as_mut_ptr(), libc::WNOHANG) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(rc == pid);
    }
}

fn waitpid_blocking(pid: libc::pid_t) -> io::Result<libc::c_int> {
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: `status` points to valid stack storage for one `c_int`.
        let rc = unsafe { libc::waitpid(pid, &raw mut status, 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        return Ok(status);
    }
}
