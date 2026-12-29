use std::ops::Range;
use std::sync::Arc;

use hlx_vfs::FileId;

use crate::error::SpanError;
use crate::span_id::{LineCol, SourceLocation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WideChar {
    col_utf8: u32,
    len_utf8: u8,
    len_utf16: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LineEntry {
    start: usize,
    wide_chars: Vec<WideChar>,
}

#[derive(Debug, Clone)]
struct LineIndexInner {
    len: usize,
    lines: Vec<LineEntry>,
}

/// Incremental UTF-8 byte-offset to `(line, col_utf8, col_utf16)` index.
///
/// Handles `\n`, `\r\n`, mixed line endings, multi-byte Unicode (CJK, math symbols, emoji),
/// empty files, and EOF positions (`byte_offset == file_len`).
///
/// Cloning (or calling [`Self::snapshot`]) is an `O(1)` copy-on-write `Arc` clone.
#[derive(Debug, Clone)]
pub struct LineIndex {
    inner: Arc<LineIndexInner>,
}

impl Default for LineIndex {
    fn default() -> Self {
        Self::new("")
    }
}

impl LineIndex {
    /// Builds a fresh [`LineIndex`] for `text`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let lines = scan_lines(text, 0);
        Self {
            inner: Arc::new(LineIndexInner {
                len: text.len(),
                lines,
            }),
        }
    }

    /// Builds a fresh [`LineIndex`] for a file that may not be UTF-8, such as Latin-1 source.
    ///
    /// Offsets always count the bytes of `source`. A byte that is not part of a UTF-8 character
    /// counts as a character of its own.
    #[must_use]
    pub fn from_bytes(source: &[u8]) -> Self {
        let mut text = String::with_capacity(source.len());
        for chunk in source.utf8_chunks() {
            text.push_str(chunk.valid());
            text.extend(chunk.invalid().iter().map(|_| '?'));
        }
        Self::new(&text)
    }

    /// Returns a cheaply cloneable immutable snapshot of this line index.
    #[must_use]
    pub fn snapshot(&self) -> Self {
        self.clone()
    }

    /// Returns the total indexed byte length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len
    }

    /// Returns `true` if the indexed text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.len == 0
    }

    /// Returns the number of indexed lines (always at least `1`).
    #[must_use]
    pub fn line_count(&self) -> u32 {
        self.inner.lines.len() as u32
    }

    /// Converts a UTF-8 `byte_offset` (including EOF `byte_offset == len`) into [`LineCol`].
    pub fn offset_to_line_col(&self, byte_offset: usize) -> Result<LineCol, SpanError> {
        if byte_offset > self.inner.len {
            return Err(SpanError::OffsetOutOfBounds {
                offset: byte_offset,
                len: self.inner.len,
            });
        }

        let line_idx = self.line_index_for_offset(byte_offset);
        let entry = &self.inner.lines[line_idx];
        let col_utf8_usize = byte_offset - entry.start;
        let col_utf8 = u32::try_from(col_utf8_usize).map_err(|_| SpanError::NumericOverflow {
            reason: "UTF-8 column offset exceeds u32::MAX",
        })?;
        let col_utf16 = utf8_to_utf16_on_line(entry, col_utf8, byte_offset)?;
        let line = u32::try_from(line_idx).map_err(|_| SpanError::NumericOverflow {
            reason: "line index exceeds u32::MAX",
        })?;

        Ok(LineCol {
            line,
            col_utf8,
            col_utf16,
        })
    }

    /// Converts a 0-based `(line, col_utf8)` pair back to a UTF-8 byte offset.
    pub fn line_col_utf8_to_offset(&self, line: u32, col_utf8: u32) -> Result<usize, SpanError> {
        let (line_idx, entry, line_len) = self.validate_line(line)?;
        let is_last_line = line_idx + 1 == self.inner.lines.len();
        let col_usize = col_utf8 as usize;
        if (is_last_line && col_usize > line_len) || (!is_last_line && col_usize >= line_len) {
            return Err(SpanError::ColumnOutOfBounds {
                line,
                col: col_utf8,
            });
        }

        let byte_offset = entry.start + col_usize;
        // Validate UTF-8 char boundary.
        let _ = utf8_to_utf16_on_line(entry, col_utf8, byte_offset)?;
        Ok(byte_offset)
    }

    /// Converts a 0-based `(line, col_utf16)` pair back to a UTF-8 byte offset.
    pub fn line_col_utf16_to_offset(&self, line: u32, col_utf16: u32) -> Result<usize, SpanError> {
        let (line_idx, entry, line_len) = self.validate_line(line)?;
        let is_last_line = line_idx + 1 == self.inner.lines.len();

        let mut delta: u32 = 0;
        for wc in &entry.wide_chars {
            let wc_col_utf16 = wc.col_utf8 - delta;
            if col_utf16 < wc_col_utf16 {
                break;
            }
            if col_utf16 == wc_col_utf16 {
                let byte_offset = entry.start + wc.col_utf8 as usize;
                return Ok(byte_offset);
            }
            if col_utf16 < wc_col_utf16 + u32::from(wc.len_utf16) {
                return Err(SpanError::InvalidUtf16Boundary { line, col_utf16 });
            }
            delta += u32::from(wc.len_utf8 - wc.len_utf16);
        }

        let col_utf8 = col_utf16
            .checked_add(delta)
            .ok_or(SpanError::NumericOverflow {
                reason: "UTF-8 column offset exceeds u32::MAX",
            })?;
        let col_usize = col_utf8 as usize;
        if (is_last_line && col_usize > line_len) || (!is_last_line && col_usize >= line_len) {
            return Err(SpanError::ColumnOutOfBounds {
                line,
                col: col_utf16,
            });
        }

        Ok(entry.start + col_usize)
    }

    /// Resolves `byte_offset` into a full [`SourceLocation`] tagged with `file_id`.
    pub fn source_location(
        &self,
        file_id: FileId,
        byte_offset: usize,
    ) -> Result<SourceLocation, SpanError> {
        let lc = self.offset_to_line_col(byte_offset)?;
        Ok(SourceLocation {
            file_id,
            line: lc.line,
            col_utf8: lc.col_utf8,
            col_utf16: lc.col_utf16,
            byte_offset,
        })
    }

    /// Incrementally patches this index after replacing `byte_range` with `replacement`.
    ///
    /// Validates bounds and UTF-8 char boundaries without panicking.
    pub fn apply_edit(
        &mut self,
        byte_range: Range<usize>,
        replacement: &str,
    ) -> Result<(), SpanError> {
        if byte_range.start > byte_range.end {
            return Err(SpanError::InvalidByteRange {
                start: byte_range.start,
                end: byte_range.end,
                reason: "start exceeds end",
            });
        }

        // Validate bounds and UTF-8 boundaries before mutating.
        let start_lc = self.offset_to_line_col(byte_range.start)?;
        let end_lc = self.offset_to_line_col(byte_range.end)?;
        let start_line = start_lc.line as usize;
        let end_line = end_lc.line as usize;

        let new_len = self
            .inner
            .len
            .checked_sub(byte_range.end - byte_range.start)
            .and_then(|v| v.checked_add(replacement.len()))
            .ok_or(SpanError::NumericOverflow {
                reason: "indexed document length overflows usize",
            })?;
        let byte_delta_i128 =
            (replacement.len() as i128) - ((byte_range.end - byte_range.start) as i128);

        let prefix_utf8 = start_lc.col_utf8;
        let suffix_old_col = end_lc.col_utf8;
        let start_line_start = self.inner.lines[start_line].start;

        let prefix_wide: Vec<WideChar> = self.inner.lines[start_line]
            .wide_chars
            .iter()
            .copied()
            .filter(|wc| wc.col_utf8 < prefix_utf8)
            .collect();

        let suffix_wide: Vec<WideChar> = self.inner.lines[end_line]
            .wide_chars
            .iter()
            .copied()
            .filter(|wc| wc.col_utf8 >= suffix_old_col)
            .collect();

        let mut patched = scan_lines(replacement, 0);
        let replacement_has_newline = patched.len() > 1;
        let last_rel_start = patched.last().map_or(0, |l| l.start);

        // Adjust first patched line to include preserved prefix.
        let first_line = &mut patched[0];
        first_line.start = start_line_start;
        let mut merged_first_wide = prefix_wide;
        for mut wc in first_line.wide_chars.drain(..) {
            wc.col_utf8 =
                wc.col_utf8
                    .checked_add(prefix_utf8)
                    .ok_or(SpanError::NumericOverflow {
                        reason: "UTF-8 column offset exceeds u32::MAX",
                    })?;
            merged_first_wide.push(wc);
        }
        first_line.wide_chars = merged_first_wide;

        // Adjust starts of any additional lines introduced by `replacement`.
        for line in patched.iter_mut().skip(1) {
            line.start =
                byte_range
                    .start
                    .checked_add(line.start)
                    .ok_or(SpanError::NumericOverflow {
                        reason: "line start offset overflows usize",
                    })?;
        }

        // Merge surviving suffix wide chars onto the last patched line.
        let last_prefix_len_usize = if replacement_has_newline {
            replacement.len() - last_rel_start
        } else {
            (prefix_utf8 as usize) + replacement.len()
        };
        let last_prefix_len =
            u32::try_from(last_prefix_len_usize).map_err(|_| SpanError::NumericOverflow {
                reason: "UTF-8 column offset exceeds u32::MAX",
            })?;
        if let Some(last_line) = patched.last_mut() {
            for mut wc in suffix_wide {
                wc.col_utf8 = last_prefix_len
                    .checked_add(wc.col_utf8 - suffix_old_col)
                    .ok_or(SpanError::NumericOverflow {
                        reason: "UTF-8 column offset exceeds u32::MAX",
                    })?;
                last_line.wide_chars.push(wc);
            }
        }

        let inner = Arc::make_mut(&mut self.inner);
        let spliced_len = patched.len();
        inner.lines.splice(start_line..=end_line, patched);
        for line in inner.lines.iter_mut().skip(start_line + spliced_len) {
            let shifted = (line.start as i128) + byte_delta_i128;
            line.start = usize::try_from(shifted).map_err(|_| SpanError::NumericOverflow {
                reason: "line start offset overflow after edit",
            })?;
        }
        inner.len = new_len;
        Ok(())
    }

    fn line_index_for_offset(&self, byte_offset: usize) -> usize {
        self.inner
            .lines
            .partition_point(|entry| entry.start <= byte_offset)
            .saturating_sub(1)
    }

    fn validate_line(&self, line: u32) -> Result<(usize, &LineEntry, usize), SpanError> {
        let line_idx = line as usize;
        if line_idx >= self.inner.lines.len() {
            return Err(SpanError::LineOutOfBounds {
                line,
                line_count: self.line_count(),
            });
        }
        let entry = &self.inner.lines[line_idx];
        let line_end = self
            .inner
            .lines
            .get(line_idx + 1)
            .map_or(self.inner.len, |next| next.start);
        Ok((line_idx, entry, line_end - entry.start))
    }
}

fn scan_lines(text: &str, base_offset: usize) -> Vec<LineEntry> {
    let mut lines = Vec::new();
    let mut current_start = base_offset;
    let mut current_wide = Vec::new();

    for (rel_byte, ch) in text.char_indices() {
        let byte_pos = base_offset + rel_byte;
        let len_utf8 = ch.len_utf8();
        if len_utf8 > 1 {
            current_wide.push(WideChar {
                col_utf8: (byte_pos - current_start) as u32,
                len_utf8: len_utf8 as u8,
                len_utf16: ch.len_utf16() as u8,
            });
        } else if ch == '\n' {
            lines.push(LineEntry {
                start: current_start,
                wide_chars: current_wide,
            });
            current_start = byte_pos + 1;
            current_wide = Vec::new();
        }
    }

    lines.push(LineEntry {
        start: current_start,
        wide_chars: current_wide,
    });
    lines
}

fn utf8_to_utf16_on_line(
    entry: &LineEntry,
    col_utf8: u32,
    byte_offset: usize,
) -> Result<u32, SpanError> {
    let mut delta: u32 = 0;
    for wc in &entry.wide_chars {
        if wc.col_utf8 >= col_utf8 {
            break;
        }
        if col_utf8 < wc.col_utf8 + u32::from(wc.len_utf8) {
            return Err(SpanError::InvalidUtf8Boundary {
                offset: byte_offset,
            });
        }
        delta += u32::from(wc.len_utf8 - wc.len_utf16);
    }
    Ok(col_utf8 - delta)
}
