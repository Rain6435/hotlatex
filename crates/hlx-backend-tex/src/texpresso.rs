//! Wire format spoken by real TeXpresso `texpresso-xetex` workers.
//!
//! This mirrors `src/frontend/sprotocol.c` of TeXpresso. Integers and floats are 32-bit
//! little-endian, paths are NUL-terminated, and every query carries a timestamp after its tag.
//! It differs from the native `hotlatex` format in [`crate::protocol`].

#![forbid(unsafe_code)]

use std::io::{Read, Write};

use crate::error::TexBridgeError;
use crate::protocol::{MAX_FRAME_PAYLOAD, canonicalize_f64};

/// Environment variable through which TeXpresso workers receive the IPC socket descriptor.
pub const TEXPRESSO_FD_ENV: &str = "TEXPRESSO_FD";

/// Longest path accepted in a query.
const MAX_PATH_LEN: usize = 64 * 1024;

/// Query sent by a TeXpresso worker.
#[derive(Debug, Clone, PartialEq)]
pub enum TexpressoQuery {
    /// `OPRD` / `OPWR`: open `path` under the worker-chosen `file_id`.
    Open {
        /// Worker-chosen descriptor ID.
        file_id: u32,
        /// Requested path.
        path: String,
        /// Four-character file kind, such as `TEX` or `PICT`.
        kind: u32,
        /// `true` for `OPWR`.
        write: bool,
    },
    /// `READ`: read up to `max_len` bytes starting at `pos`.
    Read {
        /// Open descriptor ID.
        file_id: u32,
        /// Absolute byte offset.
        pos: u32,
        /// Maximum number of bytes to return.
        max_len: u32,
    },
    /// `APND`: append `data` to an output. `file_id` is `u32::MAX` for the terminal.
    Append {
        /// Open descriptor ID.
        file_id: u32,
        /// Appended bytes.
        data: Vec<u8>,
    },
    /// `CLOS`: close a file.
    Close {
        /// Open descriptor ID.
        file_id: u32,
    },
    /// `SIZE`: ask for the size of an open input.
    Size {
        /// Open descriptor ID.
        file_id: u32,
    },
    /// `MTIM`: ask for the modification time of an open input.
    ModTime {
        /// Open descriptor ID.
        file_id: u32,
    },
    /// `SEEN`: the worker consumed the file up to `pos`. This query has no answer.
    Seen {
        /// Open descriptor ID.
        file_id: u32,
        /// Absolute byte offset.
        pos: u32,
    },
    /// `GPIC`: ask for cached picture bounds.
    GetPic {
        /// Picture path.
        path: String,
        /// Picture type.
        kind: u32,
        /// Page number.
        page: u32,
    },
    /// `SPIC`: store picture bounds.
    StorePic {
        /// Picture path.
        path: String,
        /// Picture type.
        kind: u32,
        /// Page number.
        page: u32,
        /// Bounding box in points.
        bounds: [f64; 4],
    },
    /// `CHLD`: the worker forked. The child's socket arrives through `SCM_RIGHTS`.
    Child {
        /// OS process ID of the child.
        pid: u32,
    },
}

/// Answer sent to a TeXpresso worker.
#[derive(Debug, Clone, PartialEq)]
pub enum TexpressoAnswer {
    /// The query was carried out.
    Done,
    /// The file or the picture bounds are unknown, so the worker must find them itself.
    Pass,
    /// Fork before reading any further.
    Fork,
    /// The file was opened under this path.
    Open(String),
    /// Bytes read. Empty at the end of the file.
    Read(Vec<u8>),
    /// File size in bytes.
    Size(u32),
    /// Modification time in seconds since the Unix epoch.
    ModTime(u32),
    /// Cached picture bounds.
    PicBounds([f64; 4]),
}

/// Extensions that TeX adds to a file name of the given kind when the plain name is not found.
pub(crate) fn kind_extensions(kind: u32) -> &'static [&'static str] {
    match &kind.to_le_bytes() {
        b"TEX\0" => &[".tex"],
        b"ENC\0" => &[".enc"],
        b"FMAP" => &[".map"],
        b"TFM\0" => &[".tfm"],
        b"VF\0\0" => &[".vf"],
        b"TTF\0" => &[".ttf"],
        b"TYP1" => &[".pfb"],
        b"OTF\0" => &[".otf"],
        _ => &[],
    }
}

/// Reads one query, or returns `Ok(None)` when the worker has closed its end between queries.
pub fn read_query<R: Read>(reader: &mut R) -> Result<Option<TexpressoQuery>, TexBridgeError> {
    let mut tag = [0u8; 4];
    if reader.read(&mut tag[..1])? == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut tag[1..])?;
    let _time = read_u32(reader)?;
    let query = match &tag {
        b"OPRD" | b"OPWR" => TexpressoQuery::Open {
            file_id: read_u32(reader)?,
            path: read_zstr(reader)?,
            kind: read_u32(reader)?,
            write: &tag == b"OPWR",
        },
        b"READ" => TexpressoQuery::Read {
            file_id: read_u32(reader)?,
            pos: read_u32(reader)?,
            max_len: read_u32(reader)?,
        },
        b"APND" => {
            let file_id = read_u32(reader)?;
            let len = read_u32(reader)? as usize;
            if len > MAX_FRAME_PAYLOAD {
                return Err(TexBridgeError::Protocol(format!(
                    "incoming payload length {len} exceeds max {MAX_FRAME_PAYLOAD}"
                )));
            }
            let mut data = vec![0u8; len];
            reader.read_exact(&mut data)?;
            TexpressoQuery::Append { file_id, data }
        }
        b"CLOS" => TexpressoQuery::Close {
            file_id: read_u32(reader)?,
        },
        b"SIZE" => TexpressoQuery::Size {
            file_id: read_u32(reader)?,
        },
        b"MTIM" => TexpressoQuery::ModTime {
            file_id: read_u32(reader)?,
        },
        b"SEEN" => TexpressoQuery::Seen {
            file_id: read_u32(reader)?,
            pos: read_u32(reader)?,
        },
        b"GPIC" => TexpressoQuery::GetPic {
            path: read_zstr(reader)?,
            kind: read_u32(reader)?,
            page: read_u32(reader)?,
        },
        b"SPIC" => {
            let path = read_zstr(reader)?;
            let kind = read_u32(reader)?;
            let page = read_u32(reader)?;
            let mut bounds = [0.0f64; 4];
            for slot in &mut bounds {
                *slot = canonicalize_f64(f64::from(f32::from_bits(read_u32(reader)?)));
            }
            TexpressoQuery::StorePic {
                path,
                kind,
                page,
                bounds,
            }
        }
        b"CHLD" => TexpressoQuery::Child {
            pid: read_u32(reader)?,
        },
        other => {
            return Err(TexBridgeError::Protocol(format!(
                "unknown TeXpresso query tag: {:?}",
                String::from_utf8_lossy(other)
            )));
        }
    };
    Ok(Some(query))
}

/// Writes one answer.
pub fn write_answer<W: Write>(
    writer: &mut W,
    answer: &TexpressoAnswer,
) -> Result<(), TexBridgeError> {
    let mut frame = Vec::new();
    match answer {
        TexpressoAnswer::Done => frame.extend_from_slice(b"DONE"),
        TexpressoAnswer::Pass => frame.extend_from_slice(b"PASS"),
        TexpressoAnswer::Fork => frame.extend_from_slice(b"FORK"),
        TexpressoAnswer::Open(path) => {
            frame.extend_from_slice(b"OPEN");
            push_bytes(&mut frame, path.as_bytes())?;
        }
        TexpressoAnswer::Read(data) => {
            frame.extend_from_slice(b"READ");
            push_bytes(&mut frame, data)?;
        }
        TexpressoAnswer::Size(size) => {
            frame.extend_from_slice(b"SIZE");
            frame.extend_from_slice(&size.to_le_bytes());
        }
        TexpressoAnswer::ModTime(seconds) => {
            frame.extend_from_slice(b"MTIM");
            frame.extend_from_slice(&seconds.to_le_bytes());
        }
        TexpressoAnswer::PicBounds(bounds) => {
            frame.extend_from_slice(b"GPIC");
            for &bound in bounds {
                frame.extend_from_slice(&(canonicalize_f64(bound) as f32).to_le_bytes());
            }
        }
    }
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

fn push_bytes(frame: &mut Vec<u8>, bytes: &[u8]) -> Result<(), TexBridgeError> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| TexBridgeError::Protocol("payload length overflows u32".to_owned()))?;
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(bytes);
    Ok(())
}

fn read_u32<R: Read>(reader: &mut R) -> Result<u32, TexBridgeError> {
    let mut buf = [0u8; 4];
    reader.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

fn read_zstr<R: Read>(reader: &mut R) -> Result<String, TexBridgeError> {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        if byte[0] == 0 {
            break;
        }
        if bytes.len() == MAX_PATH_LEN {
            return Err(TexBridgeError::Protocol(format!(
                "path is longer than {MAX_PATH_LEN} bytes"
            )));
        }
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes)
        .map_err(|err| TexBridgeError::Protocol(format!("invalid UTF-8 path: {err}")))
}
