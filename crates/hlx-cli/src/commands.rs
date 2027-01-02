use std::ops::Range;
use std::path::Path;
use std::time::Instant;

use hlx_backend_wasmtex::BundleSource;
use hlx_engine::{CompactionPolicy, DocumentMetadata, EngineError, ExportConfig, ExportProfile};
use hlx_pdf_inc::PdfError;
use hlx_span::LineIndex;

use crate::cli::{BackendArg, BackendArgs, ProfileArg, default_output_path, new_engine};
use crate::diagnostics::print_diagnostics;
use crate::error::CliError;
use crate::project::{ProjectWorkspace, deterministic_doc_seed};
use crate::tex_files::{
    TexFiles, cache_dir_from_environment, checksum_entries, clear_cache_dir,
    parse_blob_names_from_index,
};
use crate::watch::write_file_atomic;

pub(crate) fn run_compile(
    input: &Path,
    output: Option<&Path>,
    backend: &BackendArgs,
) -> Result<(), CliError> {
    let start = Instant::now();
    let output_path = output.map_or_else(|| default_output_path(input), Path::to_path_buf);
    let seed = deterministic_doc_seed(input);
    let (mut engine, backend) = new_engine(backend, CompactionPolicy::default(), Some(seed))?;
    let mut workspace = ProjectWorkspace::load_into(input, &mut engine, backend)?;
    let root_vpath = workspace.root_vpath().to_owned();
    let init = engine.open_root(&root_vpath)?;
    let mut diagnostics = workspace.take_encoding_notes();
    diagnostics.extend(init.diagnostics);
    let (error_count, warning_count) = print_diagnostics(&diagnostics, &workspace);
    // As with TeX, a document with errors still has pages to look at.
    let pdf_len = if error_count == 0 || init.page_count > 0 {
        // Compact and subset fonts so `hlx compile` embeds only used glyphs (like `hlx export`),
        // without changing `hlx watch`, which keeps full fonts for fast incremental updates.
        let export_bytes;
        let pdf_bytes = if init.page_count > 0 {
            let export_cfg = ExportConfig {
                profile: ExportProfile::StandardPdf20,
                doc_seed: seed,
                ..ExportConfig::default()
            };
            export_bytes = engine.export_pdf(export_cfg)?;
            export_bytes.as_slice()
        } else {
            init.pdf_bytes.as_slice()
        };
        write_file_atomic(&output_path, pdf_bytes)?;
        pdf_bytes.len()
    } else {
        0
    };
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let page_word = if init.page_count == 1 {
        "page"
    } else {
        "pages"
    };
    if error_count > 0 {
        if init.page_count > 0 {
            println!(
                "Wrote {} ({} {page_word}) in spite of the errors",
                output_path.display(),
                init.page_count
            );
        }
        return Err(CliError::CompileFailed { error_count });
    }
    let warn_suffix = if warning_count > 0 {
        format!(", {warning_count} warning(s)")
    } else {
        String::new()
    };
    println!(
        "Compiled {} -> {} ({} {page_word}, {pdf_len} B{warn_suffix}) in {elapsed_ms:.2} ms",
        input.display(),
        output_path.display(),
        init.page_count
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_export(
    input: &Path,
    output: &Path,
    profile: ProfileArg,
    title: Option<String>,
    author: Option<String>,
    subject: Option<String>,
    lang: String,
    backend: &BackendArgs,
) -> Result<(), CliError> {
    let start = Instant::now();
    let seed = deterministic_doc_seed(input);
    let (mut engine, backend) = new_engine(backend, CompactionPolicy::default(), Some(seed))?;
    let mut workspace = ProjectWorkspace::load_into(input, &mut engine, backend)?;
    let root_vpath = workspace.root_vpath().to_owned();
    let init = engine.open_root(&root_vpath)?;

    print_diagnostics(&workspace.take_encoding_notes(), &workspace);
    let (error_count, _) = print_diagnostics(&init.diagnostics, &workspace);
    if error_count > 0 {
        return Err(CliError::CompileFailed { error_count });
    }

    let export_cfg = ExportConfig {
        profile: profile.into_export_profile(),
        metadata: DocumentMetadata {
            title,
            author,
            subject,
            language: lang,
            ..DocumentMetadata::default()
        },
        doc_seed: seed,
    };

    let pdf_bytes = match engine.export_pdf(export_cfg) {
        Ok(bytes) => bytes,
        Err(EngineError::Pdf(PdfError::ComplianceViolation(issues))) => {
            return Err(CliError::ComplianceFailed {
                profile: profile.as_str().to_owned(),
                issues,
            });
        }
        Err(other) => return Err(CliError::Engine(other)),
    };

    write_file_atomic(output, &pdf_bytes)?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let page_word = if init.page_count == 1 {
        "page"
    } else {
        "pages"
    };
    println!(
        "Exported {} ({} B, profile={}, {} {page_word}) in {elapsed_ms:.2} ms",
        output.display(),
        pdf_bytes.len(),
        profile.as_str(),
        init.page_count
    );
    Ok(())
}

pub(crate) fn run_bench(
    input: &Path,
    iterations: usize,
    backend: &BackendArgs,
) -> Result<(), CliError> {
    if iterations == 0 {
        return Err(CliError::InvalidArgument {
            reason: "iterations must be >= 1".to_owned(),
        });
    }

    let seed = deterministic_doc_seed(input);
    let no_compaction = CompactionPolicy {
        max_revisions: 0,
        max_dead_byte_ratio: 0.0,
    };

    let cold_runs = iterations.clamp(1, 5);
    let mut cold_ms = Vec::with_capacity(cold_runs);
    let mut last_engine = None;
    let mut last_workspace = None;
    let mut rev0_bytes = 0usize;
    let mut page_count = 0u32;

    for _ in 0..cold_runs {
        let t0 = Instant::now();
        let (mut engine, backend) = new_engine(backend, no_compaction, Some(seed))?;
        let workspace = ProjectWorkspace::load_into(input, &mut engine, backend)?;
        let root_vpath = workspace.root_vpath().to_owned();
        let init = engine.open_root(&root_vpath)?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        cold_ms.push(elapsed_ms);
        rev0_bytes = init.pdf_bytes.len();
        page_count = init.page_count;
        last_engine = Some(engine);
        last_workspace = Some(workspace);
    }

    let (Some(mut engine), Some(workspace)) = (last_engine, last_workspace) else {
        return Err(CliError::InvalidArgument {
            reason: "failed to initialize benchmark engine".to_owned(),
        });
    };

    let root_id = workspace.root_file_id();
    let root_source = workspace.source_text(root_id).unwrap_or("").to_owned();
    let (edit_range, token_a, token_b) = find_bench_edit_site(&root_source);
    let line_index = LineIndex::new(&root_source);
    let (edit_line, edit_col) = line_index
        .offset_to_line_col(edit_range.start)
        .map_or((0, 0), |lc| (lc.line, lc.col_utf8));

    let initial_locs = engine.forward_sync(root_id, edit_line, edit_col);
    let target_page = initial_locs.first().map_or(0, |loc| loc.page_index);
    engine.set_viewport(target_page..=target_page);

    // Warmup edit to prime incremental parser/layout caches.
    let _ = engine.apply_edit(root_id, edit_range.clone(), &token_a)?;
    let _ = engine.compile_viewport_now()?;
    let mut current_len = token_a.len();

    let mut warm_ms = Vec::with_capacity(iterations);
    let mut patch_sizes = Vec::with_capacity(iterations);

    for i in 0..iterations {
        let replacement = if i % 2 == 0 { &token_b } else { &token_a };
        let range = edit_range.start..(edit_range.start + current_len);
        let t0 = Instant::now();
        let _ = engine.apply_edit(root_id, range, replacement)?;
        let patch_opt = engine.compile_viewport_now()?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        current_len = replacement.len();
        warm_ms.push(elapsed_ms);
        if let Some(patch) = patch_opt {
            patch_sizes.push(patch.appended_bytes.len());
        }
    }

    // Spatial sync microbenchmark (forward + backward).
    let sync_iters = iterations.max(20);
    let mut fwd_us = Vec::with_capacity(sync_iters);
    let mut last_loc = None;
    for _ in 0..sync_iters {
        let t0 = Instant::now();
        let locs = engine.forward_sync(root_id, edit_line, edit_col);
        fwd_us.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        if let Some(loc) = locs.first() {
            last_loc = Some(*loc);
        }
    }

    let mut bwd_us = Vec::with_capacity(sync_iters);
    if let Some(loc) = last_loc {
        let cx = loc.rect.x + loc.rect.width * 0.5;
        let cy = loc.rect.y + loc.rect.height * 0.5;
        for _ in 0..sync_iters {
            let t0 = Instant::now();
            let hit = engine.backward_sync(loc.page_index, cx, cy, 12.0);
            std::hint::black_box(hit);
            bwd_us.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        }
    }

    let cold_median = percentile_f64(&mut cold_ms, 0.50);
    let warm_median = percentile_f64(&mut warm_ms, 0.50);
    let warm_p95 = percentile_f64(&mut warm_ms, 0.95);
    let patch_median = percentile_usize(&mut patch_sizes, 0.50);
    let patch_max = patch_sizes.iter().copied().max().unwrap_or(0);
    let fwd_median = percentile_f64(&mut fwd_us, 0.50);
    let fwd_p95 = percentile_f64(&mut fwd_us, 0.95);
    let bwd_median = percentile_f64(&mut bwd_us, 0.50);
    let bwd_p95 = percentile_f64(&mut bwd_us, 0.95);

    println!("Benchmark summary: {}", input.display());
    println!(
        "  Pages: {page_count} | Rev 0 size: {rev0_bytes} B | Warm iterations: {iterations} | Cold runs: {cold_runs}"
    );
    println!("+----------------------------------+--------------------+--------------------+");
    println!("| Metric                           | Median             | p95 / Max          |");
    println!("+----------------------------------+--------------------+--------------------+");
    println!(
        "| Cold compile latency             | {cold_median:>15.2} ms | {:>18} |",
        "-"
    );
    println!("| Warm single-word edit latency    | {warm_median:>15.2} ms | {warm_p95:>15.2} ms |");
    println!("| Incremental PDF patch size       | {patch_median:>16} B | {patch_max:>16} B |");
    println!("| Spatial forward sync latency     | {fwd_median:>15.1} us | {fwd_p95:>15.1} us |");
    if bwd_us.is_empty() {
        println!(
            "| Spatial backward sync latency    | {:>18} | {:>18} |",
            "n/a", "n/a"
        );
    } else {
        println!(
            "| Spatial backward sync latency    | {bwd_median:>15.1} us | {bwd_p95:>15.1} us |"
        );
    }
    println!("+----------------------------------+--------------------+--------------------+");
    Ok(())
}

pub(crate) fn run_fetch(input: Option<&Path>, backend: &BackendArgs) -> Result<(), CliError> {
    match input {
        Some(path) => run_fetch_document(path, backend),
        None => run_fetch_all(),
    }
}

fn run_fetch_document(input: &Path, backend: &BackendArgs) -> Result<(), CliError> {
    let start = Instant::now();
    let mut fetch_backend = backend.clone();
    if fetch_backend.backend == BackendArg::Auto {
        fetch_backend.backend = BackendArg::WasmTex;
    }
    let seed = deterministic_doc_seed(input);
    let (mut engine, kind) = new_engine(&fetch_backend, CompactionPolicy::default(), Some(seed))?;
    let mut workspace = ProjectWorkspace::load_into(input, &mut engine, kind)?;
    let root_vpath = workspace.root_vpath().to_owned();
    let init = engine.open_root(&root_vpath)?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    let mut diagnostics = workspace.take_encoding_notes();
    diagnostics.extend(init.diagnostics);
    let _ = print_diagnostics(&diagnostics, &workspace);
    println!(
        "Fetched TeX files for {} in {elapsed_ms:.2} ms",
        input.display()
    );
    Ok(())
}

fn run_fetch_all() -> Result<(), CliError> {
    let start = Instant::now();
    let tex_files = TexFiles::from_environment()?;
    let top_level: Vec<String> = checksum_entries()
        .into_iter()
        .map(|(_, name)| name.to_owned())
        .collect();
    let top_summary = tex_files
        .fetch_all(&top_level)
        .map_err(|err| CliError::TexFiles {
            reason: err.to_string(),
        })?;

    let index_bytes = tex_files
        .read("index.json")
        .map_err(|err| CliError::TexFiles {
            reason: err.to_string(),
        })?
        .ok_or_else(|| CliError::TexFiles {
            reason: format!("index.json was not found at {}", tex_files.url()),
        })?;
    let blobs = parse_blob_names_from_index(&index_bytes)?;
    let blob_summary = tex_files
        .fetch_all(&blobs)
        .map_err(|err| CliError::TexFiles {
            reason: err.to_string(),
        })?;

    let downloaded = top_summary.downloaded + blob_summary.downloaded;
    let already_cached = top_summary.already_cached + blob_summary.already_cached;
    let missing = top_summary.missing + blob_summary.missing;
    let bytes = top_summary.bytes + blob_summary.bytes;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let missing_note = if missing > 0 {
        format!(", {missing} missing")
    } else {
        String::new()
    };
    println!(
        "Fetched {downloaded} file(s) ({bytes} B, {already_cached} already cached{missing_note}) \
         into {} in {elapsed_ms:.2} ms",
        tex_files.cache_dir().display()
    );
    Ok(())
}

pub(crate) fn run_cache_clear() -> Result<(), CliError> {
    let cache = cache_dir_from_environment()?;
    if clear_cache_dir(&cache)? {
        println!("Cleared TeX cache at {}", cache.display());
    } else {
        println!("TeX cache at {} is already empty", cache.display());
    }
    Ok(())
}

/// Finds a safe ASCII word inside the document body suitable for alternating single-word edits.
fn find_bench_edit_site(source: &str) -> (Range<usize>, String, String) {
    let body_start = source
        .find("\\begin{document}")
        .map_or(0, |pos| pos + "\\begin{document}".len());
    let body_end = source
        .find("\\end{document}")
        .filter(|&pos| pos >= body_start)
        .unwrap_or(source.len());

    let mut line_offset = body_start;
    for line in source[body_start..body_end].split_inclusive('\n') {
        let trimmed_start = line.len() - line.trim_start().len();
        let trimmed = &line[trimmed_start..];
        if !trimmed.starts_with('%')
            && let Some((rel_start, rel_end)) = find_plain_word(line)
        {
            let abs_start = line_offset + rel_start;
            let abs_end = line_offset + rel_end;
            let word = &source[abs_start..abs_end];
            return (abs_start..abs_end, format!("{word}A"), format!("{word}B"));
        }
        line_offset += line.len();
    }

    (
        body_end..body_end,
        " BenchA ".to_owned(),
        " BenchB ".to_owned(),
    )
}

fn find_plain_word(line: &str) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => break,
            b'\\' => {
                i += 1;
                let cmd_start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let cmd = &line[cmd_start..i];
                let skip_arg = matches!(
                    cmd,
                    "begin"
                        | "end"
                        | "label"
                        | "ref"
                        | "eqref"
                        | "pageref"
                        | "cite"
                        | "input"
                        | "include"
                        | "includegraphics"
                        | "usepackage"
                        | "documentclass"
                        | "geometry"
                        | "color"
                        | "textcolor"
                        | "url"
                        | "href"
                );
                if skip_arg {
                    i = skip_optional_and_braced(bytes, i);
                }
            }
            b'[' | b']' | b'{' | b'}' => i += 1,
            b if b.is_ascii_alphabetic() => {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                if i - start >= 3 {
                    return Some((start, i));
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn skip_optional_and_braced(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'[' {
        i += 1;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            if bytes[i] == b'[' {
                depth += 1;
            } else if bytes[i] == b']' {
                depth -= 1;
            }
            i += 1;
        }
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'{' {
        i += 1;
        let mut depth = 1usize;
        while i < bytes.len() && depth > 0 {
            if bytes[i] == b'{' {
                depth += 1;
            } else if bytes[i] == b'}' {
                depth -= 1;
            }
            i += 1;
        }
    }
    i
}

fn percentile_f64(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let idx = ((values.len() - 1) as f64 * p).round() as usize;
    values[idx.min(values.len() - 1)]
}

fn percentile_usize(values: &mut [usize], p: f64) -> usize {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let idx = ((values.len() - 1) as f64 * p).round() as usize;
    values[idx.min(values.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::find_bench_edit_site;

    #[test]
    fn bench_edit_site_skips_commands_and_labels() {
        let src = "\
\\documentclass{article}
\\begin{document}
\\section{Intro}\\label{sec:intro}
Hello benchmark paragraph.
\\end{document}
";
        let (range, a, b) = find_bench_edit_site(src);
        assert_eq!(&src[range], "Intro");
        assert_eq!(a, "IntroA");
        assert_eq!(b, "IntroB");
    }
}
