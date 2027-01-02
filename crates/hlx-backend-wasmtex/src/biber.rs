//! Biber, which makes the bibliography of most documents with `biblatex`.
//!
//! It is a Perl program that needs most of a second to load its modules. The memory behind that
//! point is kept, and later runs start from there. See `tools/biber-wasm`.

use wasmtime::{Caller, Instance, Store};

use crate::host::{self, HostState, protocol_error};

type Result<T, E = wasmtime::Error> = std::result::Result<T, E>;

/// Messages of one run that are shown.
const MAX_MESSAGES: usize = 20;

/// Memory of a Biber that has loaded all of its modules.
pub(crate) struct Loaded {
    memory: Vec<u8>,
    stack: i32,
}

/// Called by Biber when it has loaded its modules.
pub(crate) fn keep(caller: &mut Caller<'_, HostState>) -> Result<()> {
    // What the project has may not get into the runs of other projects.
    let mut reads = caller.data().files.reads.values();
    if reads.any(|record| record.contents.is_some()) {
        return Ok(());
    }
    let stack = caller
        .get_export("hlx_stack")
        .and_then(wasmtime::Extern::into_func)
        .ok_or_else(|| protocol_error("it does not tell where its stack is"))?
        .typed::<(), i32>(&*caller)?
        .call(&mut *caller, ())?;
    let memory = host::memory(caller)?.data(&*caller).to_vec();
    caller.data_mut().loaded = Some(Loaded { memory, stack });
    Ok(())
}

/// Runs Biber with the memory in `loaded`.
pub(crate) fn resume(
    store: &mut Store<HostState>,
    instance: &Instance,
    loaded: &Loaded,
) -> Result<()> {
    const PAGE: usize = 1 << 16;
    let memory = instance
        .get_memory(&mut *store, "memory")
        .ok_or_else(|| protocol_error("it exports no memory"))?;
    let missing = loaded
        .memory
        .len()
        .saturating_sub(memory.data_size(&*store));
    memory.grow(&mut *store, missing.div_ceil(PAGE) as u64)?;
    memory
        .data_mut(&mut *store)
        .get_mut(..loaded.memory.len())
        .ok_or_else(|| protocol_error("its memory did not grow"))?
        .copy_from_slice(&loaded.memory);
    let restore_stack = instance.get_typed_func::<i32, ()>(&mut *store, "hlx_restore_stack")?;
    restore_stack.call(&mut *store, loaded.stack)?;
    let resume = instance.get_typed_func::<(), ()>(&mut *store, "hlx_resume")?;
    resume.call(store, ())
}

/// Formats a clear, actionable warning for `\addbibresource[location=remote]{...}` without
/// performing any network fetch.
pub(crate) fn remote_resource_warning(url: &str) -> String {
    let filename = url
        .rsplit('/')
        .next()
        .and_then(|segment| segment.split(['?', '#']).next())
        .filter(|name| !name.is_empty())
        .unwrap_or("refs.bib");
    format!(
        "Biber: remote bibliography `{url}` is not fetched automatically; download it, add it to the project as `{filename}`, and replace `\\addbibresource[location=remote]{{{url}}}` with `\\addbibresource{{{filename}}}`"
    )
}

/// Extracts a remote bibliography URL from a Biber log line, if present.
fn extract_remote_url(line: &str) -> Option<&str> {
    if let Some(rest) = line.strip_prefix("INFO - Data source '")
        && let Some((url, _)) = rest.split_once("' is remote")
    {
        return Some(url);
    }
    if let Some(rest) = line.strip_prefix("INFO - Trying to download remote data source '")
        && let Some((url, _)) = rest.split_once('\'')
    {
        return Some(url);
    }
    let url = line
        .strip_prefix("WARN - Unable to download '")
        .or_else(|| line.strip_prefix("ERROR - Cannot find '"))
        .and_then(|rest| rest.split_once('\'').map(|(url, _)| url))?;
    if is_remote_url(url) { Some(url) } else { None }
}

fn is_remote_url(value: &str) -> bool {
    ["https://", "http://", "ftp://"]
        .iter()
        .any(|scheme| value.starts_with(scheme))
}

/// Returns what Biber said about problems. Without a bibliography, the last thing that it said is
/// the reason, if there is no other.
pub(crate) fn warnings(terminal: &str, has_output: bool) -> Vec<String> {
    let mut messages: Vec<String> = Vec::new();
    let mut reported_remote: Vec<String> = Vec::new();
    for line in terminal.lines() {
        if let Some(glob) = line.strip_prefix("INFO - Globbed data source '")
            && let Some(pattern) = glob.strip_suffix("' to ''")
        {
            let message =
                format!("Biber: cannot look for the databases `{pattern}'; name each one");
            if !messages.contains(&message) {
                messages.push(message);
            }
            continue;
        }
        if let Some(url) = extract_remote_url(line) {
            if !reported_remote.iter().any(|seen| seen == url) {
                reported_remote.push(url.to_owned());
                messages.push(remote_resource_warning(url));
            }
            continue;
        }
        let message = line
            .strip_prefix("ERROR - ")
            .or(line.strip_prefix("WARN - "));
        if let Some(message) = message {
            // It reads a copy of the database, whose name says nothing.
            let message = match message.split_once(".utf8, ") {
                Some((_, rest)) => format!("in a database, {rest}"),
                None => message.to_owned(),
            };
            let message = format!("Biber: {}", message.trim_end_matches('.'));
            if !messages.contains(&message) {
                messages.push(message);
            }
        }
    }
    let more = messages.len().saturating_sub(MAX_MESSAGES);
    if more > 0 {
        messages.truncate(MAX_MESSAGES);
        messages.push(format!("Biber: {more} more messages"));
    }
    if messages.is_empty() && !has_output {
        let said = terminal.lines().rev().find(|line| !line.trim().is_empty());
        let said = said.unwrap_or("it gave no reason").trim_end_matches('.');
        messages.push(format!("Biber made no bibliography: {said}"));
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problems_are_reported_once() {
        let terminal = "INFO - This is Biber 2.19\n\
            WARN - I didn't find a database entry for 'a' (section 0)\n\
            WARN - I didn't find a database entry for 'a' (section 0)\n\
            ERROR - Cannot find 'refs.bib'!\n\
            ERROR - BibTeX subsystem: /work/biber_tmp_a/b_4.utf8, line 2, syntax error: found \"x\"\n\
            INFO - ERRORS: 2\n";
        assert_eq!(
            warnings(terminal, false),
            [
                "Biber: I didn't find a database entry for 'a' (section 0)",
                "Biber: Cannot find 'refs.bib'!",
                "Biber: in a database, line 2, syntax error: found \"x\""
            ]
        );
        assert!(warnings("INFO - Output to x.bbl\n", true).is_empty());
    }

    #[test]
    fn a_run_without_a_result_is_never_silent() {
        assert_eq!(
            warnings("INFO - Reading 'x.bcf'\nOut of memory!\n\n", false),
            ["Biber made no bibliography: Out of memory!"]
        );
        assert_eq!(
            warnings("", false),
            ["Biber made no bibliography: it gave no reason"]
        );
    }

    #[test]
    fn patterns_are_reported() {
        let terminal = "INFO - Globbed data source '*.bib' to ''\n";
        assert_eq!(
            warnings(terminal, false),
            ["Biber: cannot look for the databases `*.bib'; name each one"]
        );
    }

    #[test]
    fn long_lists_of_messages_are_cut() {
        let terminal: String = (0..30).map(|n| format!("WARN - {n}\n")).collect();
        let messages = warnings(&terminal, true);
        assert_eq!(messages.len(), MAX_MESSAGES + 1);
        assert_eq!(
            messages.last().map(String::as_str),
            Some("Biber: 10 more messages")
        );
    }

    #[test]
    fn remote_resource_warning_explains_how_to_add_the_file() {
        assert_eq!(
            remote_resource_warning("https://example.com/bib/refs.bib"),
            "Biber: remote bibliography `https://example.com/bib/refs.bib` is not fetched automatically; download it, add it to the project as `refs.bib`, and replace `\\addbibresource[location=remote]{https://example.com/bib/refs.bib}` with `\\addbibresource{refs.bib}`"
        );
        assert_eq!(
            remote_resource_warning("https://example.com/refs.bib?v=2#top"),
            "Biber: remote bibliography `https://example.com/refs.bib?v=2#top` is not fetched automatically; download it, add it to the project as `refs.bib`, and replace `\\addbibresource[location=remote]{https://example.com/refs.bib?v=2#top}` with `\\addbibresource{refs.bib}`"
        );
        assert_eq!(
            remote_resource_warning("https://example.com/bib/"),
            "Biber: remote bibliography `https://example.com/bib/` is not fetched automatically; download it, add it to the project as `refs.bib`, and replace `\\addbibresource[location=remote]{https://example.com/bib/}` with `\\addbibresource{refs.bib}`"
        );
    }

    #[test]
    fn remote_resources_in_logs_produce_one_actionable_warning() {
        let terminal = "\
            INFO - Data source 'https://example.com/refs.bib' is remote\n\
            WARN - Unable to download 'https://example.com/refs.bib'\n\
            ERROR - Cannot find 'https://example.com/refs.bib'!\n";
        assert_eq!(
            warnings(terminal, false),
            [remote_resource_warning("https://example.com/refs.bib")]
        );

        let terminal = "INFO - Trying to download remote data source 'http://host.test/a.bib'\n";
        assert_eq!(
            warnings(terminal, false),
            [remote_resource_warning("http://host.test/a.bib")]
        );

        let terminal = "ERROR - Cannot find 'https://example.com/only-error.bib'!\n";
        assert_eq!(
            warnings(terminal, false),
            [remote_resource_warning(
                "https://example.com/only-error.bib"
            )]
        );
    }
}
