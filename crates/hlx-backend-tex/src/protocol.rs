//! Native `hotlatex` binary wire protocol for the checkpointed TeX bridge.
//!
//! All multi-byte integers are encoded in little-endian byte order. Every message begins with a
//! 4-byte ASCII tag. Real TeXpresso workers use a different layout, see [`crate::texpresso`].

use std::io::{Read, Write};

use crate::error::TexBridgeError;

/// TeXpresso-compatible server handshake magic.
pub const TEXPRESSO_SERVER_MAGIC: &[u8; 12] = b"TEXPRESSOS01";

/// TeXpresso-compatible client handshake magic.
pub const TEXPRESSO_CLIENT_MAGIC: &[u8; 12] = b"TEXPRESSOC01";

/// Native `hotlatex` bidirectional handshake magic.
pub const HLX_TEX_MAGIC: &[u8; 8] = b"HLXTEX01";

/// Maximum permitted length in bytes for a single variable-length frame payload (64 MiB).
pub const MAX_FRAME_PAYLOAD: usize = 64 * 1024 * 1024;

/// Wire protocol spoken with a worker, starting with the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HandshakeMode {
    /// Protocol of TeXpresso's `texpresso-xetex` (`TEXPRESSOS01` / `TEXPRESSOC01`).
    #[default]
    TeXpresso,
    /// Native `hotlatex` protocol (`HLXTEX01` / `HLXTEX01`).
    HlxTex,
}

impl HandshakeMode {
    /// Bytes sent by the host server during handshake.
    #[must_use]
    pub const fn server_magic(self) -> &'static [u8] {
        match self {
            Self::TeXpresso => TEXPRESSO_SERVER_MAGIC,
            Self::HlxTex => HLX_TEX_MAGIC,
        }
    }

    /// Bytes expected from the worker client during handshake.
    #[must_use]
    pub const fn client_magic(self) -> &'static [u8] {
        match self {
            Self::TeXpresso => TEXPRESSO_CLIENT_MAGIC,
            Self::HlxTex => HLX_TEX_MAGIC,
        }
    }
}

/// File access mode passed in [`ClientMessage::Open`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OpenMode {
    /// Read-only access (served from `hlx-vfs` overlays first).
    Read = 0,
    /// Write-only access (captured in memory buffers for `.xdv`, `.synctex`, `.aux`, `.log`).
    Write = 1,
    /// Read/write access.
    ReadWrite = 2,
}

impl OpenMode {
    /// Decodes a wire byte into an [`OpenMode`].
    pub fn from_u8(raw: u8) -> Result<Self, TexBridgeError> {
        match raw {
            0 => Ok(Self::Read),
            1 => Ok(Self::Write),
            2 => Ok(Self::ReadWrite),
            other => Err(TexBridgeError::Protocol(format!(
                "invalid open mode byte: {other}"
            ))),
        }
    }
}

/// Message sent from the TeX worker (client) to the `hlx-backend-tex` coordinator (server).
#[derive(Debug, Clone, PartialEq)]
pub enum ClientMessage {
    /// Request to open a virtual file path with the given mode and worker-assigned `file_id`.
    Open {
        /// Worker-assigned descriptor ID.
        file_id: u32,
        /// Requested open mode.
        mode: OpenMode,
        /// Virtual or filesystem path requested by TeX.
        path: String,
    },
    /// Request up to `max_len` bytes from an open read file.
    Read {
        /// Descriptor ID previously opened via [`Self::Open`].
        file_id: u32,
        /// Maximum number of bytes to read.
        max_len: u32,
    },
    /// Report the exact byte offset observed by the worker in `file_id`.
    Seen {
        /// Descriptor ID previously opened via [`Self::Open`].
        file_id: u32,
        /// Exact byte offset consumed by the worker.
        byte_pos: u64,
    },
    /// Register a newly forked child snapshot process (socket FD sent via `SCM_RIGHTS` on Unix).
    Child {
        /// OS process ID of the newly forked child snapshot.
        pid: u32,
    },
    /// Append/write bytes to a captured output file (`.xdv`, `.synctex`, `.aux`, `.log`).
    Write {
        /// Descriptor ID previously opened via [`Self::Open`].
        file_id: u32,
        /// Raw bytes written by the worker.
        data: Vec<u8>,
    },
    /// Seek to an absolute byte position in an open file.
    Seek {
        /// Descriptor ID previously opened via [`Self::Open`].
        file_id: u32,
        /// Target absolute byte offset.
        pos: u64,
    },
    /// Close an open file descriptor.
    Close {
        /// Descriptor ID previously opened via [`Self::Open`].
        file_id: u32,
    },
    /// Store bounding box metadata for an external image or PDF page in the coordinator cache.
    StorePic {
        /// Logical image or PDF path.
        path: String,
        /// Backend-specific image kind discriminator.
        kind: u8,
        /// 1-based page index for multi-page PDFs (0 for raster images).
        page: u32,
        /// Bounding box `[llx, lly, urx, ury]` in points.
        bounds: [f64; 4],
    },
    /// Query cached bounding box metadata for an external image or PDF page.
    GetPic {
        /// Logical image or PDF path.
        path: String,
        /// Backend-specific image kind discriminator.
        kind: u8,
        /// 1-based page index for multi-page PDFs (0 for raster images).
        page: u32,
    },
    /// Notify the coordinator that this worker run completed with `exit_code`.
    Done {
        /// Worker exit status (`0` on clean success).
        exit_code: i32,
    },
}

/// Message sent from the `hlx-backend-tex` coordinator (server) to the TeX worker (client).
#[derive(Debug, Clone, PartialEq)]
pub enum ServerMessage {
    /// Acknowledge successful completion of a request.
    Done,
    /// Decline to serve a file or pic lookup (worker should fall back or compute it).
    Pass,
    /// Response payload for [`ClientMessage::Read`]. Empty indicates EOF.
    Read {
        /// Bytes read from the VFS.
        data: Vec<u8>,
    },
    /// Instruct the worker to `fork()` a checkpoint before consuming further input.
    Fork,
    /// Instruct the active worker to flush its read-ahead input buffers after a VFS change.
    Flush,
    /// Cached bounding box returned for [`ClientMessage::GetPic`].
    PicBounds([f64; 4]),
}

/// Performs the server side of the binary protocol handshake.
pub fn server_handshake<S: Read + Write>(
    stream: &mut S,
    mode: HandshakeMode,
) -> Result<(), TexBridgeError> {
    let send = mode.server_magic();
    let expected = mode.client_magic();
    stream.write_all(send)?;
    stream.flush()?;

    let mut actual = vec![0u8; expected.len()];
    stream.read_exact(&mut actual)?;
    if actual.as_slice() != expected {
        return Err(TexBridgeError::HandshakeMismatch {
            expected: String::from_utf8_lossy(expected).into_owned(),
            actual: String::from_utf8_lossy(&actual).into_owned(),
        });
    }
    Ok(())
}

/// Performs the client side of the binary protocol handshake.
pub fn client_handshake<S: Read + Write>(
    stream: &mut S,
    mode: HandshakeMode,
) -> Result<(), TexBridgeError> {
    let expected = mode.server_magic();
    let send = mode.client_magic();

    let mut actual = vec![0u8; expected.len()];
    stream.read_exact(&mut actual)?;
    if actual.as_slice() != expected {
        return Err(TexBridgeError::HandshakeMismatch {
            expected: String::from_utf8_lossy(expected).into_owned(),
            actual: String::from_utf8_lossy(&actual).into_owned(),
        });
    }

    stream.write_all(send)?;
    stream.flush()?;
    Ok(())
}

/// Encodes and writes a [`ClientMessage`] to `writer`.
pub fn write_client_message<W: Write>(
    writer: &mut W,
    msg: &ClientMessage,
) -> Result<(), TexBridgeError> {
    match msg {
        ClientMessage::Open {
            file_id,
            mode,
            path,
        } => {
            writer.write_all(b"OPEN")?;
            writer.write_all(&file_id.to_le_bytes())?;
            writer.write_all(&[*mode as u8])?;
            write_lp_str(writer, path)?;
        }
        ClientMessage::Read { file_id, max_len } => {
            writer.write_all(b"READ")?;
            writer.write_all(&file_id.to_le_bytes())?;
            writer.write_all(&max_len.to_le_bytes())?;
        }
        ClientMessage::Seen { file_id, byte_pos } => {
            writer.write_all(b"SEEN")?;
            writer.write_all(&file_id.to_le_bytes())?;
            writer.write_all(&byte_pos.to_le_bytes())?;
        }
        ClientMessage::Child { pid } => {
            writer.write_all(b"CHLD")?;
            writer.write_all(&pid.to_le_bytes())?;
        }
        ClientMessage::Write { file_id, data } => {
            writer.write_all(b"WRIT")?;
            writer.write_all(&file_id.to_le_bytes())?;
            write_lp_bytes(writer, data)?;
        }
        ClientMessage::Seek { file_id, pos } => {
            writer.write_all(b"SEEK")?;
            writer.write_all(&file_id.to_le_bytes())?;
            writer.write_all(&pos.to_le_bytes())?;
        }
        ClientMessage::Close { file_id } => {
            writer.write_all(b"CLOS")?;
            writer.write_all(&file_id.to_le_bytes())?;
        }
        ClientMessage::StorePic {
            path,
            kind,
            page,
            bounds,
        } => {
            writer.write_all(b"SPIC")?;
            write_lp_str(writer, path)?;
            writer.write_all(&[*kind])?;
            writer.write_all(&page.to_le_bytes())?;
            for &b in bounds {
                writer.write_all(&canonicalize_f64(b).to_le_bytes())?;
            }
        }
        ClientMessage::GetPic { path, kind, page } => {
            writer.write_all(b"GPIC")?;
            write_lp_str(writer, path)?;
            writer.write_all(&[*kind])?;
            writer.write_all(&page.to_le_bytes())?;
        }
        ClientMessage::Done { exit_code } => {
            writer.write_all(b"DONE")?;
            writer.write_all(&exit_code.to_le_bytes())?;
        }
    }
    writer.flush()?;
    Ok(())
}

/// Reads a single [`ClientMessage`] from `reader`, returning `Ok(None)` on clean EOF at a message
/// boundary.
pub fn read_client_message<R: Read>(
    reader: &mut R,
) -> Result<Option<ClientMessage>, TexBridgeError> {
    let mut tag = [0u8; 4];
    let first = reader.read(&mut tag[0..1])?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut tag[1..4])?;
    read_client_message_body(&tag, reader).map(Some)
}

/// Decodes the body of a [`ClientMessage`] given its already-read 4-byte ASCII `tag`.
pub fn read_client_message_body<R: Read>(
    tag: &[u8; 4],
    reader: &mut R,
) -> Result<ClientMessage, TexBridgeError> {
    match tag {
        b"OPEN" => {
            let file_id = read_u32(reader)?;
            let mode = OpenMode::from_u8(read_u8(reader)?)?;
            let path = read_lp_str(reader)?;
            Ok(ClientMessage::Open {
                file_id,
                mode,
                path,
            })
        }
        b"READ" => {
            let file_id = read_u32(reader)?;
            let max_len = read_u32(reader)?;
            Ok(ClientMessage::Read { file_id, max_len })
        }
        b"SEEN" => {
            let file_id = read_u32(reader)?;
            let byte_pos = read_u64(reader)?;
            Ok(ClientMessage::Seen { file_id, byte_pos })
        }
        b"CHLD" => {
            let pid = read_u32(reader)?;
            Ok(ClientMessage::Child { pid })
        }
        b"WRIT" => {
            let file_id = read_u32(reader)?;
            let data = read_lp_bytes(reader)?;
            Ok(ClientMessage::Write { file_id, data })
        }
        b"SEEK" => {
            let file_id = read_u32(reader)?;
            let pos = read_u64(reader)?;
            Ok(ClientMessage::Seek { file_id, pos })
        }
        b"CLOS" => {
            let file_id = read_u32(reader)?;
            Ok(ClientMessage::Close { file_id })
        }
        b"SPIC" => {
            let path = read_lp_str(reader)?;
            let kind = read_u8(reader)?;
            let page = read_u32(reader)?;
            let mut bounds = [0.0f64; 4];
            for slot in &mut bounds {
                *slot = canonicalize_f64(read_f64(reader)?);
            }
            Ok(ClientMessage::StorePic {
                path,
                kind,
                page,
                bounds,
            })
        }
        b"GPIC" => {
            let path = read_lp_str(reader)?;
            let kind = read_u8(reader)?;
            let page = read_u32(reader)?;
            Ok(ClientMessage::GetPic { path, kind, page })
        }
        b"DONE" => {
            let exit_code = read_i32(reader)?;
            Ok(ClientMessage::Done { exit_code })
        }
        other => Err(TexBridgeError::Protocol(format!(
            "unknown client message tag: {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

/// Encodes and writes a [`ServerMessage`] to `writer`.
pub fn write_server_message<W: Write>(
    writer: &mut W,
    msg: &ServerMessage,
) -> Result<(), TexBridgeError> {
    match msg {
        ServerMessage::Done => {
            writer.write_all(b"DONE")?;
        }
        ServerMessage::Pass => {
            writer.write_all(b"PASS")?;
        }
        ServerMessage::Read { data } => {
            writer.write_all(b"READ")?;
            write_lp_bytes(writer, data)?;
        }
        ServerMessage::Fork => {
            writer.write_all(b"FORK")?;
        }
        ServerMessage::Flush => {
            writer.write_all(b"FLSH")?;
        }
        ServerMessage::PicBounds(bounds) => {
            writer.write_all(b"GPIC")?;
            for &b in bounds {
                writer.write_all(&canonicalize_f64(b).to_le_bytes())?;
            }
        }
    }
    writer.flush()?;
    Ok(())
}

/// Reads a single [`ServerMessage`] from `reader`.
pub fn read_server_message<R: Read>(reader: &mut R) -> Result<ServerMessage, TexBridgeError> {
    let mut tag = [0u8; 4];
    reader.read_exact(&mut tag)?;
    match &tag {
        b"DONE" => Ok(ServerMessage::Done),
        b"PASS" => Ok(ServerMessage::Pass),
        b"READ" => {
            let data = read_lp_bytes(reader)?;
            Ok(ServerMessage::Read { data })
        }
        b"FORK" => Ok(ServerMessage::Fork),
        b"FLSH" => Ok(ServerMessage::Flush),
        b"GPIC" => {
            let mut bounds = [0.0f64; 4];
            for slot in &mut bounds {
                *slot = canonicalize_f64(read_f64(reader)?);
            }
            Ok(ServerMessage::PicBounds(bounds))
        }
        other => Err(TexBridgeError::Protocol(format!(
            "unknown server message tag: {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

/// Canonicalizes `-0.0` to `+0.0` for deterministic serialization and hashing.
#[inline]
pub(crate) fn canonicalize_f64(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

fn write_lp_bytes<W: Write>(writer: &mut W, bytes: &[u8]) -> Result<(), TexBridgeError> {
    if bytes.len() > MAX_FRAME_PAYLOAD {
        return Err(TexBridgeError::Protocol(format!(
            "payload length {} exceeds max {MAX_FRAME_PAYLOAD}",
            bytes.len()
        )));
    }
    let len = u32::try_from(bytes.len())
        .map_err(|_| TexBridgeError::Protocol("payload length overflows u32".to_owned()))?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(bytes)?;
    Ok(())
}

fn write_lp_str<W: Write>(writer: &mut W, s: &str) -> Result<(), TexBridgeError> {
    write_lp_bytes(writer, s.as_bytes())
}

fn read_u8<R: Read>(reader: &mut R) -> Result<u8, TexBridgeError> {
    let mut buf = [0u8; 1];
    reader.read_exact(&mut buf)?;
    Ok(buf[0])
}

fn read_u32<R: Read>(reader: &mut R) -> Result<u32, TexBridgeError> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_i32<R: Read>(reader: &mut R) -> Result<i32, TexBridgeError> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    Ok(i32::from_le_bytes(buf))
}

fn read_u64<R: Read>(reader: &mut R) -> Result<u64, TexBridgeError> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf)?;
    Ok(u64::from_le_bytes(buf))
}

fn read_f64<R: Read>(reader: &mut R) -> Result<f64, TexBridgeError> {
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf)?;
    Ok(f64::from_le_bytes(buf))
}

fn read_lp_bytes<R: Read>(reader: &mut R) -> Result<Vec<u8>, TexBridgeError> {
    let len = read_u32(reader)? as usize;
    if len > MAX_FRAME_PAYLOAD {
        return Err(TexBridgeError::Protocol(format!(
            "incoming payload length {len} exceeds max {MAX_FRAME_PAYLOAD}"
        )));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(buf)
}

fn read_lp_str<R: Read>(reader: &mut R) -> Result<String, TexBridgeError> {
    let bytes = read_lp_bytes(reader)?;
    String::from_utf8(bytes)
        .map_err(|err| TexBridgeError::Protocol(format!("invalid UTF-8 string field: {err}")))
}
