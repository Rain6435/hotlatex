use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use hlx_backend::Severity;
use hlx_engine::{CompactionPolicy, EngineEvent, HotLatexEngine, Rect, RevisionPatch};

use crate::cli::{BackendArgs, default_output_path, new_engine};
use crate::diagnostics::print_diagnostics;
use crate::error::CliError;
use crate::project::{ProjectWorkspace, deterministic_doc_seed, modified_time};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(50);
const WATCH_SETTLE_DELAY: Duration = Duration::from_millis(20);

/// Manages append-only ISO 32000-2 incremental PDF writes on disk with atomic compaction rewrites.
#[derive(Debug)]
pub struct PdfDiskWriter {
    path: PathBuf,
    written_len: u64,
}

impl PdfDiskWriter {
    /// Atomically writes Revision 0 bytes to `path` and begins tracking its byte length.
    pub fn write_initial(path: impl Into<PathBuf>, rev0_bytes: &[u8]) -> Result<Self, CliError> {
        let path = path.into();
        write_file_atomic(&path, rev0_bytes)?;
        Ok(Self {
            path,
            written_len: rev0_bytes.len() as u64,
        })
    }

    /// Appends a [`RevisionPatch`] directly at `patch.base_byte_offset`.
    ///
    /// Returns [`CliError::PatchOffsetMismatch`] without modifying the file if
    /// `patch.base_byte_offset` does not match the current tracked file length.
    pub fn append_patch(&mut self, patch: &RevisionPatch) -> Result<usize, CliError> {
        if patch.base_byte_offset != self.written_len {
            return Err(CliError::PatchOffsetMismatch {
                expected: self.written_len,
                actual: patch.base_byte_offset,
            });
        }

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path)
            .map_err(|source| CliError::Io {
                path: self.path.clone(),
                source,
            })?;

        file.seek(SeekFrom::Start(patch.base_byte_offset))
            .map_err(|source| CliError::Io {
                path: self.path.clone(),
                source,
            })?;
        file.write_all(&patch.appended_bytes)
            .map_err(|source| CliError::Io {
                path: self.path.clone(),
                source,
            })?;
        file.flush().map_err(|source| CliError::Io {
            path: self.path.clone(),
            source,
        })?;

        let appended = patch.appended_bytes.len();
        self.written_len = self.written_len.saturating_add(appended as u64);
        Ok(appended)
    }

    /// Atomically replaces the PDF on disk with a freshly compacted full PDF buffer.
    pub fn rewrite_compacted(&mut self, full_pdf_bytes: &[u8]) -> Result<usize, CliError> {
        write_file_atomic(&self.path, full_pdf_bytes)?;
        self.written_len = full_pdf_bytes.len() as u64;
        Ok(full_pdf_bytes.len())
    }

    /// Returns the total byte length currently tracked on disk.
    #[must_use]
    pub const fn written_len(&self) -> u64 {
        self.written_len
    }

    /// Returns the destination PDF path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Atomically writes `bytes` to `path` via a sibling temporary file and rename.
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|source| CliError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output.pdf");
    let tmp_name = format!(".{file_name}.{pid}.{seq}.hlx.tmp");
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.flush()?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CliError::Io {
            path: tmp_path,
            source,
        });
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CliError::Io {
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
}

/// Formats a compact single-line telemetry update for `hlx watch`.
#[must_use]
pub fn format_watch_telemetry(
    revision: u64,
    appended_bytes: usize,
    latency_ms: f32,
    dirty_rects: &[(u32, Vec<Rect>)],
    error_count: usize,
) -> String {
    let mut pages = BTreeSet::new();
    let mut total_rects = 0usize;
    for &(page_idx, ref rects) in dirty_rects {
        if !rects.is_empty() {
            pages.insert(page_idx.saturating_add(1));
            total_rects = total_rects.saturating_add(rects.len());
        }
    }

    let rect_word = if total_rects == 1 { "rect" } else { "rects" };
    let dirty_summary = if pages.is_empty() {
        format!("{total_rects} {rect_word}")
    } else if pages.len() == 1 {
        let page_num = pages.iter().next().copied().unwrap_or(1);
        format!("page {page_num}, {total_rects} {rect_word}")
    } else {
        let list: Vec<String> = pages.iter().map(u32::to_string).collect();
        format!("pages {}, {total_rects} {rect_word}", list.join(", "))
    };

    let err_word = if error_count == 1 { "error" } else { "errors" };
    format!(
        "[rev={revision}] +{appended_bytes} B appended in {latency_ms:.1} ms (dirty: {dirty_summary}) | {error_count} {err_word}"
    )
}

pub(crate) fn run_watch(
    input: &Path,
    output: Option<&Path>,
    backend: &BackendArgs,
    viewport_page: u32,
) -> Result<(), CliError> {
    let output_path = output.map_or_else(|| default_output_path(input), Path::to_path_buf);
    let seed = deterministic_doc_seed(input);
    let (mut engine, backend) = new_engine(backend, CompactionPolicy::default(), Some(seed))?;
    let mut workspace = ProjectWorkspace::load_into(input, &mut engine, backend)?;
    let root_vpath = workspace.root_vpath().to_owned();
    let init = engine.open_root(&root_vpath)?;
    workspace.track_read_files(&mut engine)?;

    let vp_idx = viewport_page
        .saturating_sub(1)
        .min(init.page_count.saturating_sub(1));
    engine.set_viewport(vp_idx..=vp_idx);

    let mut writer = PdfDiskWriter::write_initial(&output_path, &init.pdf_bytes)?;
    print_diagnostics(&workspace.take_encoding_notes(), &workspace);
    let (init_errors, _) = print_diagnostics(&init.diagnostics, &workspace);
    let init_err_word = if init_errors == 1 { "error" } else { "errors" };
    println!(
        "[rev=0] wrote {} -> {} ({} pages, {} B, viewport: page {}) | {} {init_err_word}",
        input.display(),
        output_path.display(),
        init.page_count,
        init.pdf_bytes.len(),
        vp_idx.saturating_add(1),
        init_errors
    );
    println!("Watching project files for changes (press Ctrl-C to stop)...");

    let running = Arc::new(AtomicBool::new(true));
    let running_flag = Arc::clone(&running);
    ctrlc::set_handler(move || {
        running_flag.store(false, Ordering::SeqCst);
    })
    .map_err(|err| CliError::SignalHandler {
        reason: err.to_string(),
    })?;

    while running.load(Ordering::SeqCst) {
        thread::sleep(WATCH_POLL_INTERVAL);
        if !running.load(Ordering::SeqCst) {
            break;
        }

        let changed = poll_and_apply_changes(&mut workspace, &mut engine)?;
        if !changed {
            continue;
        }
        print_diagnostics(&workspace.take_encoding_notes(), &workspace);

        let _ = engine.compile_viewport_now()?;
        let vp_events = engine.poll_events();
        let mut printed_diags_this_cycle = false;
        for event in vp_events {
            match event {
                EngineEvent::ViewportUpdated {
                    revision,
                    patch,
                    dirty_rects,
                    diagnostics,
                    latency_ms,
                } => {
                    let appended = writer.append_patch(&patch)?;
                    let err_count = diagnostics
                        .iter()
                        .filter(|d| d.severity == Severity::Error)
                        .count();
                    println!(
                        "{}",
                        format_watch_telemetry(
                            revision,
                            appended,
                            latency_ms,
                            &dirty_rects,
                            err_count
                        )
                    );
                    if !diagnostics.is_empty() {
                        let _ = print_diagnostics(&diagnostics, &workspace);
                        printed_diags_this_cycle = true;
                    }
                }
                EngineEvent::DiagnosticsUpdated { diagnostics } => {
                    if !printed_diags_this_cycle && !diagnostics.is_empty() {
                        let _ = print_diagnostics(&diagnostics, &workspace);
                        printed_diags_this_cycle = true;
                    }
                }
                EngineEvent::SessionCompacted {
                    new_full_pdf_len,
                    reclaimed_bytes,
                } => {
                    let _ = writer.rewrite_compacted(engine.current_pdf_bytes())?;
                    println!(
                        "[compact] rewrote {new_full_pdf_len} B (reclaimed {reclaimed_bytes} B)"
                    );
                }
                EngineEvent::BackgroundConverged { .. } => {}
            }
        }

        let _ = engine.drive_background_convergence()?;
        workspace.track_read_files(&mut engine)?;
        let bg_events = engine.poll_events();
        let compacted = bg_events
            .iter()
            .any(|ev| matches!(ev, EngineEvent::SessionCompacted { .. }));

        if compacted {
            let full_bytes = engine.current_pdf_bytes();
            let _ = writer.rewrite_compacted(full_bytes)?;
            for event in bg_events {
                if let EngineEvent::SessionCompacted {
                    new_full_pdf_len,
                    reclaimed_bytes,
                } = event
                {
                    println!(
                        "[compact] rewrote {new_full_pdf_len} B (reclaimed {reclaimed_bytes} B)"
                    );
                }
            }
        } else {
            for event in bg_events {
                match event {
                    EngineEvent::BackgroundConverged {
                        revision,
                        patch: Some(patch),
                        dirty_rects,
                        ..
                    } => {
                        let appended = writer.append_patch(&patch)?;
                        let err_count = engine
                            .diagnostics()
                            .iter()
                            .filter(|d| d.severity == Severity::Error)
                            .count();
                        println!(
                            "{}",
                            format_watch_telemetry(
                                revision,
                                appended,
                                0.0,
                                &dirty_rects,
                                err_count
                            )
                        );
                    }
                    EngineEvent::DiagnosticsUpdated { diagnostics }
                        if !printed_diags_this_cycle && !diagnostics.is_empty() =>
                    {
                        let _ = print_diagnostics(&diagnostics, &workspace);
                        printed_diags_this_cycle = true;
                    }
                    _ => {}
                }
            }
        }
    }

    println!("Shutting down hlx watch...");
    drop(engine);
    Ok(())
}

fn poll_and_apply_changes(
    workspace: &mut ProjectWorkspace,
    engine: &mut HotLatexEngine,
) -> Result<bool, CliError> {
    let tracked = workspace.tracked_file_ids();
    let mut any_changed = false;
    let mut any_text_changed = false;

    for file_id in tracked {
        let Some((disk_path, is_text, vpath, last_modified)) = workspace
            .file(file_id)
            .map(|f| (f.disk_path.clone(), f.is_text, f.vpath.clone(), f.modified))
        else {
            continue;
        };

        let modified = modified_time(&disk_path);
        // Read the file whenever mtime changed (or is unavailable on this filesystem).
        let should_read = modified.is_none() || modified != last_modified;
        if !should_read {
            continue;
        }

        // Wait briefly for editors doing non-atomic truncate+write saves to finish flushing.
        thread::sleep(WATCH_SETTLE_DELAY);
        let Some((new_bytes, modified)) = workspace.read(&disk_path) else {
            continue;
        };
        if let Some(entry) = workspace.file_mut(file_id) {
            entry.modified = modified;
        }

        if is_text {
            any_text_changed |= workspace
                .file(file_id)
                .is_some_and(|file| file.last_bytes != new_bytes);
            if !workspace.update_text(file_id, new_bytes, engine)? {
                continue;
            }
            workspace.discover_new_references(file_id, engine)?;
            any_changed = true;
        } else {
            let unchanged = workspace
                .file(file_id)
                .is_some_and(|f| f.last_bytes == new_bytes);
            if unchanged {
                continue;
            }
            let _ = engine.mount_file(&vpath, new_bytes.clone())?;
            if let Some(entry) = workspace.file_mut(file_id) {
                entry.last_bytes = new_bytes;
            }
            any_changed = true;
        }
    }

    if any_text_changed {
        any_changed |= workspace.update_encodings(engine)?;
    }
    Ok(any_changed)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use hlx_engine::{EngineConfig, HotLatexEngine, Rect};
    use hlx_vfs::FileProvider;

    use super::{format_watch_telemetry, poll_and_apply_changes};
    use crate::cli::BackendArg;
    use crate::project::ProjectWorkspace;

    fn directory(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("hlx-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("paper")).unwrap();
        path
    }

    /// Writes a file with a modification time that differs from all others.
    fn write(path: &Path, text: impl AsRef<[u8]>, seconds: u64) {
        fs::write(path, text).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    }

    fn text<'a>(workspace: &'a ProjectWorkspace, name: &str) -> Option<&'a str> {
        let files = workspace.tracked_file_ids().into_iter();
        let mut files = files.filter_map(|id| workspace.file(id));
        files.find(|file| file.vpath == name)?.last_text.as_deref()
    }

    #[test]
    fn edits_during_the_first_compilation_are_noticed() {
        let base = directory("early-edits");
        let main = base.join("paper/main.tex");
        write(&main, "\\input{part}", 1);
        let part = base.join("paper/part.tex");
        write(&part, "one", 1);
        let style = base.join("paper/local.sty");
        write(&style, "one", 1);

        let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
        let mut workspace =
            ProjectWorkspace::load_into(&main, &mut engine, BackendArg::WasmTex).unwrap();
        // Read by TeX itself, while the document is typeset.
        let directory = workspace.directory.clone().unwrap();
        directory.read_file("local.sty").unwrap().unwrap();
        write(&part, "two", 2);
        write(&style, "two", 2);
        workspace.track_read_files(&mut engine).unwrap();

        assert!(poll_and_apply_changes(&mut workspace, &mut engine).unwrap());
        for name in ["part.tex", "local.sty"] {
            assert_eq!(text(&workspace, name), Some("two"));
        }
        assert!(!poll_and_apply_changes(&mut workspace, &mut engine).unwrap());
        fs::remove_dir_all(base).unwrap();
    }

    /// Source in Latin-1.
    fn latin1(text: &str) -> Vec<u8> {
        text.chars().map(|c| u8::try_from(c).unwrap()).collect()
    }

    #[test]
    fn edits_of_other_encodings_are_followed() {
        // The engine gets a copy in UTF-8, except for the backend that reads bytes itself. For
        // XeLaTeX, that copy also says that it is UTF-8.
        for backend in [BackendArg::Rust, BackendArg::Tex, BackendArg::WasmTex] {
            let base = directory(&format!("encodings-{backend:?}"));
            let main = base.join("paper/main.tex");
            let part = base.join("paper/part.tex");
            let source = |encoding: &str, word: &str| {
                format!("\\usepackage[{encoding}]{{inputenc}}\n\\input{{part}} {word}")
            };
            write(&main, latin1(&source("latin1", "é")), 1);
            write(&part, latin1("¤é"), 1);

            let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
            let mut workspace = ProjectWorkspace::load_into(&main, &mut engine, backend).unwrap();
            assert_eq!(text(&workspace, "part.tex"), Some("¤é"));
            let keeps_bytes = backend == BackendArg::WasmTex;
            let notes = if keeps_bytes { 0 } else { 2 };
            assert_eq!(workspace.take_encoding_notes().len(), notes);

            let mut poll = |workspace: &mut ProjectWorkspace, main_text: &str, part_text: &str| {
                assert!(poll_and_apply_changes(workspace, &mut engine).unwrap());
                assert!(!poll_and_apply_changes(workspace, &mut engine).unwrap());
                for (name, expected) in [("main.tex", main_text), ("part.tex", part_text)] {
                    assert_eq!(text(workspace, name), Some(expected), "{backend:?}");
                    let ids = workspace.tracked_file_ids().into_iter();
                    let file = ids.map(|id| (id, workspace.file(id).unwrap()));
                    let (id, file) = file.into_iter().find(|(_, f)| f.vpath == name).unwrap();
                    let length = match backend {
                        BackendArg::WasmTex => file.last_bytes.len(),
                        BackendArg::Auto | BackendArg::Rust => expected.len(),
                        BackendArg::Tex => expected.replace("[latin", "[utf").len(),
                    };
                    assert_eq!(engine.line_index(id).unwrap().len(), length, "{backend:?}");
                }
                workspace.take_encoding_notes().len()
            };

            // Nothing new to say about an edit.
            write(&part, latin1("¤éà"), 2);
            let main_text = source("latin1", "é");
            assert_eq!(poll(&mut workspace, &main_text, "¤éà"), 0);
            // The main file decides how the other one is read.
            write(&main, latin1(&source("latin9", "é")), 3);
            let main_text = source("latin9", "é");
            assert_eq!(poll(&mut workspace, &main_text, "€éà"), notes);
            // An editor saves it as UTF-8, and then not.
            write(&part, "é€", 4);
            assert_eq!(poll(&mut workspace, &main_text, "é€"), 0);
            write(&part, "é€e", 5);
            assert_eq!(poll(&mut workspace, &main_text, "é€e"), 0);
            write(&part, latin1("è¤"), 6);
            assert_eq!(poll(&mut workspace, &main_text, "è€"), notes / 2);

            assert_eq!(fs::read(&part).unwrap(), latin1("è¤"));
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_project_are_not_followed() {
        use std::os::unix::fs::symlink;

        let base = directory("links");
        write(&base.join("secret.tex"), "secret", 1);
        let main = base.join("paper/main.tex");
        write(&main, "\\input{link}\\input{inner}\\input{later}", 1);
        write(&base.join("paper/real.tex"), "real", 1);
        write(&base.join("paper/later.tex"), "real", 1);
        for (target, link) in [
            ("../secret.tex", "link.tex"),
            ("../secret.tex", "main.bbl"),
            ("real.tex", "inner.tex"),
        ] {
            symlink(target, base.join("paper").join(link)).unwrap();
        }

        let mut engine = HotLatexEngine::new(EngineConfig::default()).unwrap();
        let mut workspace =
            ProjectWorkspace::load_into(&main, &mut engine, BackendArg::WasmTex).unwrap();
        for name in ["link.tex", "main.bbl"] {
            assert_eq!(text(&workspace, name), None);
        }
        assert_eq!(text(&workspace, "inner.tex"), Some("real"));

        // A file may also become such a link later.
        fs::remove_file(base.join("paper/later.tex")).unwrap();
        symlink("../secret.tex", base.join("paper/later.tex")).unwrap();
        assert!(!poll_and_apply_changes(&mut workspace, &mut engine).unwrap());
        assert_eq!(text(&workspace, "later.tex"), Some("real"));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn formats_watch_telemetry_variants() {
        let rect = Rect::new(10.0, 20.0, 100.0, 30.0).unwrap();
        let single = format_watch_telemetry(3, 912, 6.4, &[(1, vec![rect])], 0);
        assert_eq!(
            single,
            "[rev=3] +912 B appended in 6.4 ms (dirty: page 2, 1 rect) | 0 errors"
        );

        let multi =
            format_watch_telemetry(4, 1024, 8.2, &[(0, vec![rect, rect]), (2, vec![rect])], 1);
        assert_eq!(
            multi,
            "[rev=4] +1024 B appended in 8.2 ms (dirty: pages 1, 3, 3 rects) | 1 error"
        );
    }
}
