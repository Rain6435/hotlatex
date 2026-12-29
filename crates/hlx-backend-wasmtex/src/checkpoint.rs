//! Pages and checkpoints of a running XeTeX or pdfTeX.
//!
//! TeX keeps its whole state in linear memory, and between two commands it holds nothing on the
//! WebAssembly stack. A copy of the memory from such a safe point is therefore a checkpoint. The
//! first one is a full copy, which lives in the engine's own memory above its heap; the others
//! hold the pages of memory that differ from it. See `tools/xetex-wasm/src/host.c`.

use std::time::{Duration, Instant};

use hlx_backend::CancelToken;
use hlx_backend_tex::TexPageStream;
use wasmtime::{Caller, Instance, Memory, Store, TypedFunc};

use crate::biber;
use crate::error::WasmTexError;
use crate::host::{
    HostState, SavedFiles, Signal, engine_memory, protocol_error, read_numbers, slice, slice_mut,
};
use crate::project::{Change, WORK, lock};

type Result<T, E = wasmtime::Error> = std::result::Result<T, E>;

/// Bits of the `events` argument of the engine's safe points.
const EVENT_LINE: i32 = 1;
const EVENT_PAGE: i32 = 2;

/// Typesetting time between two automatic checkpoints.
const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CHECKPOINTS: usize = 32;
/// Room for the engine to grow after the first checkpoint, before the copy of its memory.
const HEAP_HEADROOM: u32 = 96 << 20;
/// Space for lists of ranges and pages, after the copy of the memory.
const LIST_SPACE: u32 = 4 << 20;
/// Offset of a second list in that space.
const SECOND_LIST: u32 = 1024;
/// Space for the description of a page, at first and at most.
const FIRST_INFO_SPACE: u32 = 64 << 10;
const MAX_INFO_SPACE: u32 = 16 << 20;
const PAGE: u32 = 4096;
const WASM_PAGE: usize = 65_536;

/// Functions of the engine, besides the usual entry point.
#[derive(Clone)]
struct Functions {
    stack: TypedFunc<(), i32>,
    restore_stack: TypedFunc<i32, ()>,
    resume: TypedFunc<(), ()>,
    flush: TypedFunc<(), ()>,
    positions: TypedFunc<(), ()>,
    heap_end: TypedFunc<(), i32>,
    pending_dvi: TypedFunc<i32, ()>,
    keep_copy: TypedFunc<i32, ()>,
    used_ranges: TypedFunc<(i32, i32), i32>,
    changed_pages: TypedFunc<(i32, i32, i32), i32>,
    written_pages: TypedFunc<i32, i32>,
    /// Only pdfTeX has this.
    page_info: Option<TypedFunc<(i32, i32), i32>>,
}

/// File format in which the engine writes its pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageFormat {
    /// XeTeX's variant of DVI.
    Xdv,
    Pdf,
}

impl PageFormat {
    const fn extension(self) -> &'static str {
        match self {
            Self::Xdv => "xdv",
            Self::Pdf => "pdf",
        }
    }
}

struct Checkpoint {
    /// Start and end of each part of the memory that was in use.
    ranges: Vec<[u32; 2]>,
    /// Pages that differ from the full copy, with their contents.
    pages: Vec<u32>,
    contents: Vec<u8>,
    files: SavedFiles,
    shipped: usize,
    output_end: usize,
    synctex_end: usize,
}

/// One run of TeX over the document, or what an edit left of it.
pub(crate) struct Pass {
    functions: Option<Functions>,
    stream: TexPageStream,
    /// Name of the output files, as an absolute path without extension.
    output: String,
    format: PageFormat,
    /// Whether the first checkpoint cannot wait for `\begin{document}`, which plain TeX lacks.
    is_plain: bool,
    /// Position of the C stack at safe points.
    stack: Option<i32>,
    /// Where the engine's memory at the first checkpoint is kept.
    copy_address: Option<u32>,
    checkpoints: Vec<Checkpoint>,
    /// Whether the memory has room for checkpoints.
    checkpointing: bool,
    last_checkpoint: Instant,
    /// Last edit, close to which more edits are likely.
    last_edit: Option<Change>,
    pub(crate) shipped: usize,
    output_end: usize,
    synctex_end: usize,
    /// Number of pages after which the engine pauses.
    pub(crate) page_goal: usize,
}

impl Pass {
    pub(crate) fn new(
        stream: TexPageStream,
        job_name: &str,
        format: PageFormat,
        is_plain: bool,
        last_edit: Option<Change>,
    ) -> Self {
        Self {
            functions: None,
            stream,
            output: format!("{WORK}/{job_name}"),
            format,
            is_plain,
            stack: None,
            copy_address: None,
            checkpoints: Vec::new(),
            checkpointing: true,
            last_checkpoint: Instant::now(),
            last_edit,
            shipped: 0,
            output_end: 0,
            synctex_end: 0,
            page_goal: usize::MAX,
        }
    }

    fn functions(&self) -> Result<Functions> {
        self.functions
            .clone()
            .ok_or_else(|| protocol_error("it reached a safe point before its start"))
    }
}

fn pass(state: &mut HostState) -> Result<&mut Pass> {
    state
        .pass
        .as_mut()
        .ok_or_else(|| protocol_error("only TeX makes pages"))
}

/// Looks up the functions of the engine.
pub(crate) fn connect(store: &mut Store<HostState>, instance: &Instance) -> Result<()> {
    macro_rules! function {
        ($name:literal) => {
            instance.get_typed_func(&mut *store, $name)?
        };
    }
    let page_info = match pass(store.data_mut())?.format {
        PageFormat::Xdv => None,
        PageFormat::Pdf => Some(function!("hlx_page_info")),
    };
    let functions = Functions {
        stack: function!("hlx_stack"),
        restore_stack: function!("hlx_restore_stack"),
        resume: function!("hlx_resume"),
        flush: function!("hlx_flush"),
        positions: function!("hlx_positions"),
        heap_end: function!("hlx_heap_end"),
        pending_dvi: function!("hlx_pending_dvi"),
        keep_copy: function!("hlx_keep_copy"),
        used_ranges: function!("hlx_used_ranges"),
        changed_pages: function!("hlx_changed_pages"),
        written_pages: function!("hlx_written_pages"),
        page_info,
    };
    pass(store.data_mut())?.functions = Some(functions);
    Ok(())
}

/// Continues at the safe point where the engine was left, or that a checkpoint put back.
pub(crate) fn resume(store: &mut Store<HostState>) -> Result<()> {
    let pass = pass(store.data_mut())?;
    let functions = pass.functions()?;
    let stack = pass
        .stack
        .ok_or_else(|| protocol_error("it was not left at a safe point"))?;
    functions.restore_stack.call(&mut *store, stack)?;
    functions.resume.call(store, ())
}

/// Writes buffered output of the engine.
pub(crate) fn flush(store: &mut Store<HostState>) -> Result<()> {
    pass(store.data_mut())?.functions()?.flush.call(store, ())
}

/// Called by the engine between two commands, if there are `events` or some time has passed.
pub(crate) fn safe_point(mut caller: Caller<'_, HostState>, events: i32) -> Result<()> {
    if caller.data().pass.is_none() {
        return biber::keep(&mut caller);
    }
    let now = Instant::now();
    let functions = pass(caller.data_mut())?.functions()?;
    if pass(caller.data_mut())?.stack.is_none() {
        let stack = functions.stack.call(&mut caller, ())?;
        pass(caller.data_mut())?.stack = Some(stack);
    }
    if events != 0 {
        caller.data_mut().watchdog.progress(now);
        if events & EVENT_PAGE != 0 {
            ship(&mut caller, &functions)?;
        }
        if pass(caller.data_mut())?.checkpointing
            && wants_checkpoint(&mut caller, &functions, events, now)?
        {
            take_checkpoint(&mut caller, &functions)?;
        }
    }
    let pass = pass(caller.data_mut())?;
    let reached = pass.shipped >= pass.page_goal;
    if reached || caller.data().watchdog.is_cancelled() {
        return Err(Signal::Pause.into());
    }
    Ok(())
}

// --- Output ---------------------------------------------------------------------------------------

/// Hands the page that TeX just finished to the stream.
fn ship(caller: &mut Caller<'_, HostState>, functions: &Functions) -> Result<()> {
    let limit = caller.data().limits.pages;
    if pass(caller.data_mut())?.shipped >= limit {
        return Err(Signal::Fault(WasmTexError::PageLimit { limit }).into());
    }
    functions.flush.call(&mut *caller, ())?;
    let list = functions.heap_end.call(&mut *caller, ())?;
    let end = list.cast_unsigned().saturating_add(16);
    let memory = engine_memory(&mut *caller)?;
    if !reserve(caller, memory, end)? {
        return Err(protocol_error("there is no room behind its heap"));
    }
    functions.pending_dvi.call(&mut *caller, list)?;
    let info = page_info(caller, functions, memory, end)?;

    let (bytes, state) = memory.data_and_store_mut(&mut *caller);
    let pending = read_numbers(bytes, list.cast_unsigned(), 4)?;
    let pass = state.pass.as_ref();
    let pass = pass.ok_or_else(|| protocol_error("only TeX has safe points"))?;
    // The output so far consists of what was written and what TeX still holds in its buffer. Some
    // of the latter may belong to earlier pages.
    let mut xdv = Vec::new();
    let mut skipped = pass.output_end;
    for part in [
        state.output(&format!("{}.{}", pass.output, pass.format.extension())),
        slice(bytes, pending[0], pending[1])?,
        slice(bytes, pending[2], pending[3])?,
    ] {
        xdv.extend_from_slice(part.get(skipped..).unwrap_or_default());
        skipped = skipped.saturating_sub(part.len());
    }
    // SyncTeX renames its file at the end of the document.
    let synctex = state.output(&format!("{}.synctex(busy)", pass.output));
    let synctex_end = synctex.len();
    let synctex = synctex.get(pass.synctex_end..).unwrap_or_default().to_vec();

    if let Some(pass) = state.pass.as_mut() {
        pass.output_end += xdv.len();
        pass.synctex_end = synctex_end;
        pass.shipped += 1;
        match info {
            Some(info) => pass.stream.push_pdf_page(xdv, info, synctex),
            None => pass.stream.push_page(xdv, synctex),
        }
    }
    Ok(())
}

/// Asks pdfTeX about the page. The space from `address` is free up to the copy of the memory.
fn page_info(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    memory: Memory,
    address: u32,
) -> Result<Option<String>> {
    let Some(page_info) = &functions.page_info else {
        return Ok(None);
    };
    let copy_address = pass(caller.data_mut())?.copy_address;
    let mut capacity = FIRST_INFO_SPACE;
    loop {
        let end = address.saturating_add(capacity);
        let is_free = copy_address.is_none_or(|copy| end <= copy);
        if !is_free || !reserve(caller, memory, end)? {
            return Err(protocol_error("there is no room to describe a page"));
        }
        let arguments = (address.cast_signed(), capacity.cast_signed());
        let length = page_info.call(&mut *caller, arguments)?;
        let length = u32::try_from(length)
            .map_err(|_| protocol_error("it described a page of impossible length"))?;
        if length < capacity {
            let text = slice(memory.data(&*caller), address, length)?;
            return Ok(Some(String::from_utf8_lossy(text).into_owned()));
        }
        if length >= MAX_INFO_SPACE {
            return Err(protocol_error("its description of a page is too long"));
        }
        capacity = length + 1;
    }
}

/// Hands over what pdfTeX wrote after its last page.
pub(crate) fn finish(state: &HostState) {
    if let Some(pass) = &state.pass
        && pass.format == PageFormat::Pdf
    {
        let pdf = state.output(&format!("{}.pdf", pass.output));
        let end = pdf.get(pass.output_end..).unwrap_or_default();
        pass.stream.push_pdf_end(end.to_vec());
    }
}

// --- Checkpoints ----------------------------------------------------------------------------------

fn wants_checkpoint(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    events: i32,
    now: Instant,
) -> Result<bool> {
    let pass = pass(caller.data_mut())?;
    let is_due = now.duration_since(pass.last_checkpoint) >= CHECKPOINT_INTERVAL;
    if events & EVENT_LINE == 0 && !is_due {
        return Ok(false);
    }
    functions.positions.call(&mut *caller, ())?;

    let state = caller.data();
    let Some(pass) = &state.pass else {
        return Ok(false);
    };
    let mut project = lock(&state.project);
    for (path, position) in state.files.open_sources() {
        let Ok(Some(source)) = project.read(path) else {
            continue;
        };
        let rest = source.get(position..).unwrap_or_default();
        // Everything that depends on the `.aux` file starts here.
        if begins_document(rest) || pass.is_plain && pass.checkpoints.is_empty() {
            return Ok(true);
        }
        let is_edited = pass.last_edit.as_ref().is_some_and(|edit| {
            let line = rest.iter().position(|byte| *byte == b'\n');
            let end = position + line.map_or(rest.len() + 1, |line| line + 1);
            edit.path == path && (position..end).contains(&edit.offset)
        });
        if is_edited && !pass.checkpoints.is_empty() {
            return Ok(true);
        }
    }
    Ok(is_due && !pass.checkpoints.is_empty())
}

fn begins_document(line: &[u8]) -> bool {
    line.trim_ascii_start()
        .strip_prefix(b"\\begin")
        .is_some_and(|rest| rest.trim_ascii_start().starts_with(b"{document}"))
}

fn take_checkpoint(caller: &mut Caller<'_, HostState>, functions: &Functions) -> Result<()> {
    functions.flush.call(&mut *caller, ())?;
    let heap_end = functions.heap_end.call(&mut *caller, ())?.cast_unsigned();
    let heap_end = heap_end.next_multiple_of(PAGE);
    let memory = engine_memory(&mut *caller)?;

    let (ranges, pages) = match pass(caller.data_mut())?.copy_address {
        None => {
            let address = heap_end.saturating_add(HEAP_HEADROOM);
            let end = address.saturating_mul(2).saturating_add(LIST_SPACE);
            if !reserve(caller, memory, end)? {
                pass(caller.data_mut())?.checkpointing = false;
                return Ok(());
            }
            functions
                .keep_copy
                .call(&mut *caller, address.cast_signed())?;
            pass(caller.data_mut())?.copy_address = Some(address);
            let ranges = used_ranges(caller, functions, memory, address, heap_end)?;
            let bytes = memory.data_mut(&mut *caller);
            for [start, end] in &ranges {
                copy(bytes, *start, address + start, end.saturating_sub(*start))?;
            }
            (ranges, Vec::new())
        }
        Some(address) => {
            let ranges = used_ranges(caller, functions, memory, address, heap_end)?;
            // The ranges are still where the engine listed them.
            let list = lists(address);
            let count = i32::try_from(ranges.len()).unwrap_or(i32::MAX);
            let arguments = (
                list.cast_signed(),
                count,
                (list + SECOND_LIST).cast_signed(),
            );
            let count = functions.changed_pages.call(&mut *caller, arguments)?;
            let count = list_length(count, 1)?;
            let pages = read_numbers(memory.data(&*caller), list + SECOND_LIST, count)?;
            (ranges, pages)
        }
    };

    let mut contents = Vec::with_capacity(pages.len() * PAGE as usize);
    for page in &pages {
        contents.extend_from_slice(slice(memory.data(&*caller), *page, PAGE)?);
    }
    let budget = caller.data().limits.checkpoints;
    let files = caller.data().save_files();
    let pass = pass(caller.data_mut())?;
    make_space(&mut pass.checkpoints, contents.len(), budget);
    pass.checkpoints.push(Checkpoint {
        ranges,
        pages,
        contents,
        files,
        shipped: pass.shipped,
        output_end: pass.output_end,
        synctex_end: pass.synctex_end,
    });
    pass.stream.checkpoint();
    pass.last_checkpoint = Instant::now();
    Ok(())
}

fn used_ranges(
    caller: &mut Caller<'_, HostState>,
    functions: &Functions,
    memory: Memory,
    copy_address: u32,
    heap_end: u32,
) -> Result<Vec<[u32; 2]>> {
    let list = lists(copy_address);
    let arguments = (heap_end.cast_signed(), list.cast_signed());
    let count = functions.used_ranges.call(&mut *caller, arguments)?;
    let count = list_length(count, 2)?;
    let numbers = read_numbers(memory.data(&*caller), list, count * 2)?;
    Ok(numbers.as_chunks::<2>().0.to_vec())
}

fn lists(copy_address: u32) -> u32 {
    copy_address.saturating_mul(2)
}

/// Checks the length of a list with `size` numbers per item, which the engine returned.
fn list_length(count: i32, size: u32) -> Result<usize> {
    let limit = (LIST_SPACE - SECOND_LIST) / 4 / size;
    match u32::try_from(count) {
        Ok(count) if count <= limit => Ok(count as usize),
        _ => Err(protocol_error("it returned a list of impossible length")),
    }
}

/// Copies `length` bytes inside the engine's memory.
fn copy(memory: &mut [u8], from: u32, to: u32, length: u32) -> Result<()> {
    slice(memory, from, length)?;
    slice(memory, to, length)?;
    let from = from as usize;
    memory.copy_within(from..from + length as usize, to as usize);
    Ok(())
}

/// Drops the checkpoints that are closest to their neighbours until `added` bytes have space.
fn make_space(checkpoints: &mut Vec<Checkpoint>, added: usize, budget: usize) {
    let used: usize = checkpoints.iter().map(|saved| saved.contents.len()).sum();
    let mut bytes = used + added;
    while checkpoints.len() > 2 && (checkpoints.len() >= MAX_CHECKPOINTS || bytes > budget) {
        let gap = |index: &usize| checkpoints[index + 1].shipped - checkpoints[index - 1].shipped;
        let victim = (1..checkpoints.len() - 1).min_by_key(gap).unwrap_or(1);
        bytes -= checkpoints.remove(victim).contents.len();
    }
}

/// Goes back to the last checkpoint that the current files would lead to as well. Returns `false`
/// if there is none, in which case the engine has to start again.
pub(crate) fn rewind(store: &mut Store<HostState>, edit: Option<Change>) -> Result<bool> {
    // An engine that fails here must not be used again.
    //
    // The user may have looked at the pages for a long time, which does not count.
    store.data_mut().watchdog.resume(&CancelToken::new());
    store.set_epoch_deadline(1);
    let state = store.data_mut();
    let Some(pass) = state.pass.as_mut() else {
        return Ok(false);
    };
    if edit.is_some() {
        pass.last_edit = edit;
    }
    let mut project = lock(&state.project);
    while let Some(checkpoint) = pass.checkpoints.last() {
        let mut valid = true;
        for (path, record) in &checkpoint.files.state.reads {
            let now = project.read(path).map_err(WasmTexError::from);
            let now = now.map_err(Signal::Fault)?;
            if !record.allows(now.as_ref()) {
                valid = false;
                break;
            }
        }
        if valid {
            break;
        }
        pass.checkpoints.pop();
    }
    drop(project);
    let (Some(address), Some(checkpoint)) = (pass.copy_address, pass.checkpoints.pop()) else {
        return Ok(false);
    };
    let functions = pass.functions()?;
    restore(store, &functions, address, &checkpoint)?;

    let state = store.data_mut();
    state.restore_files(&checkpoint.files);
    // From here on, the run depends on the files as they are now.
    let mut project = lock(&state.project);
    for (path, record) in &mut state.files.reads {
        if let Ok(now) = project.read(path) {
            record.contents = now;
        }
    }
    drop(project);
    state.watchdog.restart();
    if let Some(pass) = state.pass.as_mut() {
        pass.shipped = checkpoint.shipped;
        pass.output_end = checkpoint.output_end;
        pass.synctex_end = checkpoint.synctex_end;
        pass.last_checkpoint = Instant::now();
        pass.stream.rewind(checkpoint.shipped);
        pass.checkpoints.push(checkpoint);
    }
    Ok(true)
}

fn restore(
    store: &mut Store<HostState>,
    functions: &Functions,
    copy_address: u32,
    checkpoint: &Checkpoint,
) -> Result<()> {
    let list = lists(copy_address);
    let count = functions
        .written_pages
        .call(&mut *store, list.cast_signed())?;
    let count = list_length(count, 1)?;
    let memory = engine_memory(&mut *store)?;
    let written = read_numbers(memory.data(&*store), list, count)?;
    let bytes = memory.data_mut(store);
    let ranges = checkpoint
        .ranges
        .iter()
        .map(|[start, end]| (*start, end.saturating_sub(*start)));
    for (start, length) in ranges.chain(written.into_iter().map(|page| (page, PAGE))) {
        copy(bytes, copy_address.saturating_add(start), start, length)?;
    }
    let (contents, _) = checkpoint.contents.as_chunks::<{ PAGE as usize }>();
    for (page, contents) in checkpoint.pages.iter().zip(contents) {
        slice_mut(bytes, *page, PAGE)?.copy_from_slice(contents);
    }
    Ok(())
}

/// Grows the memory to at least `end` bytes, or returns `false` if it may not get that large.
fn reserve(caller: &mut Caller<'_, HostState>, memory: Memory, end: u32) -> Result<bool> {
    let missing = (end as usize).saturating_sub(memory.data_size(&*caller));
    if missing == 0 {
        return Ok(true);
    }
    caller.data_mut().limiter.by_host = true;
    let grown = memory.grow(&mut *caller, missing.div_ceil(WASM_PAGE) as u64);
    caller.data_mut().limiter.by_host = false;
    Ok(grown.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_of_the_document_is_found() {
        assert!(begins_document(b"  \\begin {document}\nx"));
        assert!(!begins_document(b"\\begin{documents}"));
        assert!(!begins_document(b"x \\begin{document}"));
    }

    #[test]
    fn impossible_lists_are_refused() {
        assert_eq!(list_length(3, 2).unwrap(), 3);
        assert!(list_length(-1, 1).is_err());
        assert!(list_length(i32::MAX, 1).is_err());
        assert!(copy(&mut [0; 16], 8, 0, 9).is_err());
        assert!(copy(&mut [0; 16], 0, u32::MAX, 1).is_err());
    }
}
