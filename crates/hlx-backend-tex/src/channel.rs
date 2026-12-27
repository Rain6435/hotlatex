//! Coordinator end of a worker socket, hiding which wire format the worker speaks.

#![forbid(unsafe_code)]

use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

use crate::error::TexBridgeError;
use crate::protocol::{
    ClientMessage, HandshakeMode, OpenMode, ServerMessage, write_server_message,
};
use crate::texpresso::{
    TexpressoAnswer, TexpressoQuery, kind_extensions, read_query, write_answer,
};
use crate::unix_ipc::{read_client_frame_unix, recv_bytes_with_fd};

const INBOX_SIZE: usize = 8 * 1024;

/// Request received from a worker.
#[derive(Debug)]
pub(crate) enum WorkerRequest {
    /// Request that exists in both wire formats.
    Message(ClientMessage),
    /// Open an input whose name may lack one of `extensions` (TeXpresso only).
    OpenInput {
        file_id: u32,
        path: String,
        extensions: &'static [&'static str],
    },
    /// Read from an absolute offset (TeXpresso only).
    ReadAt {
        file_id: u32,
        pos: u32,
        max_len: u32,
    },
    /// Size of an open input (TeXpresso only).
    Size { file_id: u32 },
    /// Modification time of an open input (TeXpresso only).
    ModTime,
}

/// Socket connected to one worker process.
#[derive(Debug)]
pub(crate) struct WorkerChannel {
    stream: UnixStream,
    mode: HandshakeMode,
    inbox: Vec<u8>,
    inbox_pos: usize,
    /// Descriptor received ahead of the `CHLD` query it belongs to.
    received_fd: Option<OwnedFd>,
}

impl WorkerChannel {
    pub(crate) fn new(stream: UnixStream, mode: HandshakeMode) -> Self {
        Self {
            stream,
            mode,
            inbox: Vec::new(),
            inbox_pos: 0,
            received_fd: None,
        }
    }

    pub(crate) fn is_texpresso(&self) -> bool {
        self.mode == HandshakeMode::TeXpresso
    }

    /// Receives the next request and, for a fork, the socket of the new child. Returns `Ok(None)`
    /// when the worker has exited.
    pub(crate) fn receive(
        &mut self,
    ) -> Result<Option<(WorkerRequest, Option<UnixStream>)>, TexBridgeError> {
        if self.mode == HandshakeMode::HlxTex {
            let frame = read_client_frame_unix(&mut self.stream)?;
            return Ok(frame.map(|(msg, child)| (WorkerRequest::Message(msg), child)));
        }

        let Some(query) = read_query(self)? else {
            return Ok(None);
        };
        let mut child = None;
        let message = match query {
            TexpressoQuery::Read {
                file_id,
                pos,
                max_len,
            } => {
                let request = WorkerRequest::ReadAt {
                    file_id,
                    pos,
                    max_len,
                };
                return Ok(Some((request, None)));
            }
            TexpressoQuery::Size { file_id } => {
                return Ok(Some((WorkerRequest::Size { file_id }, None)));
            }
            TexpressoQuery::ModTime { .. } => return Ok(Some((WorkerRequest::ModTime, None))),
            TexpressoQuery::Open {
                file_id,
                path,
                kind,
                write: false,
            } => {
                let request = WorkerRequest::OpenInput {
                    file_id,
                    path,
                    extensions: kind_extensions(kind),
                };
                return Ok(Some((request, None)));
            }
            TexpressoQuery::Open { file_id, path, .. } => ClientMessage::Open {
                file_id,
                mode: OpenMode::Write,
                path,
            },
            TexpressoQuery::Append { file_id, data } => ClientMessage::Write { file_id, data },
            TexpressoQuery::Close { file_id } => ClientMessage::Close { file_id },
            TexpressoQuery::Seen { file_id, pos } => ClientMessage::Seen {
                file_id,
                byte_pos: u64::from(pos),
            },
            TexpressoQuery::GetPic { path, kind, page } => ClientMessage::GetPic {
                path,
                kind: pic_kind(kind)?,
                page,
            },
            TexpressoQuery::StorePic {
                path,
                kind,
                page,
                bounds,
            } => ClientMessage::StorePic {
                path,
                kind: pic_kind(kind)?,
                page,
                bounds,
            },
            TexpressoQuery::Child { pid } => {
                child = self.received_fd.take().map(UnixStream::from);
                ClientMessage::Child { pid }
            }
        };
        Ok(Some((WorkerRequest::Message(message), child)))
    }

    /// Answers a request.
    pub(crate) fn send(&mut self, msg: ServerMessage) -> Result<(), TexBridgeError> {
        if self.mode == HandshakeMode::HlxTex {
            return write_server_message(&mut self.stream, &msg);
        }
        let answer = match msg {
            ServerMessage::Done => TexpressoAnswer::Done,
            ServerMessage::Pass => TexpressoAnswer::Pass,
            ServerMessage::Fork => TexpressoAnswer::Fork,
            ServerMessage::Read { data } => TexpressoAnswer::Read(data),
            ServerMessage::PicBounds(bounds) => TexpressoAnswer::PicBounds(bounds),
            // Forking already drops the read-ahead of a TeXpresso worker.
            ServerMessage::Flush => return Ok(()),
        };
        write_answer(&mut self.stream, &answer)
    }

    /// Confirms that `path` was opened.
    pub(crate) fn send_opened(&mut self, path: &str) -> Result<(), TexBridgeError> {
        if self.is_texpresso() {
            write_answer(&mut self.stream, &TexpressoAnswer::Open(path.to_owned()))
        } else {
            self.send(ServerMessage::Done)
        }
    }

    pub(crate) fn send_size(&mut self, size: u32) -> Result<(), TexBridgeError> {
        write_answer(&mut self.stream, &TexpressoAnswer::Size(size))
    }

    pub(crate) fn send_mod_time(&mut self, seconds: u32) -> Result<(), TexBridgeError> {
        write_answer(&mut self.stream, &TexpressoAnswer::ModTime(seconds))
    }
}

/// Buffered reads that keep any descriptor passed along with the bytes.
impl Read for WorkerChannel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.inbox_pos == self.inbox.len() {
            self.inbox.resize(INBOX_SIZE, 0);
            self.inbox_pos = 0;
            let received = recv_bytes_with_fd(&self.stream, &mut self.inbox);
            self.inbox
                .truncate(received.as_ref().map_or(0, |(count, _)| *count));
            let (_, fd) = received?;
            if fd.is_some() {
                self.received_fd = fd;
            }
        }
        let available = &self.inbox[self.inbox_pos..];
        let count = available.len().min(buf.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.inbox_pos += count;
        Ok(count)
    }
}

fn pic_kind(kind: u32) -> Result<u8, TexBridgeError> {
    u8::try_from(kind).map_err(|_| TexBridgeError::Protocol(format!("invalid picture type {kind}")))
}
