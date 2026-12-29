//! [`StreamedTexBackend`] with pages that a host's TeX engine typesets, restarts and corrects.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use hlx_backend::{BackendError, CancelToken, CompileOutput, CompilerBackend};
use hlx_backend_tex::{StreamedTexBackend, TexPageStream, XdvBuilder, pt_to_sp};
use hlx_vfs::{EmptyBundleProvider, FileId, Vfs};

const SOURCE: &str = "\\documentclass{article}\n\\begin{document}\nHello\n\\end{document}\n";

struct Host {
    stream: TexPageStream,
    backend: StreamedTexBackend,
    vfs: Vfs,
    root: FileId,
}

impl Host {
    fn new() -> Self {
        let mut vfs = Vfs::new();
        let root = vfs
            .mount_file("main.tex", SOURCE.as_bytes().to_vec())
            .unwrap();
        let stream = TexPageStream::new();
        let mut backend = StreamedTexBackend::new(stream.clone(), Arc::new(EmptyBundleProvider));
        backend.open_root(root, &vfs).unwrap();
        Self {
            stream,
            backend,
            vfs,
            root,
        }
    }

    /// Ships page `number` with a rule of the given height.
    fn ship(&self, number: i32, height: f64) {
        self.stream.push_page(page(number, height), Vec::new());
    }

    fn converge(&mut self) -> CompileOutput {
        self.backend
            .converge_background(&self.vfs, &CancelToken::new())
            .unwrap()
    }

    fn compile(&mut self, page: u32) -> Result<CompileOutput, BackendError> {
        self.backend
            .compile_viewport(&self.vfs, page, &CancelToken::new())
    }
}

fn page(number: i32, height: f64) -> Vec<u8> {
    page_with(number, height, &[])
}

fn page_with(number: i32, height: f64, specials: &[&str]) -> Vec<u8> {
    let mut xdv = XdvBuilder::new();
    if number == 1 {
        xdv.preamble(7, "stream");
    }
    xdv.bop(number).down4(pt_to_sp(100.0));
    for special in specials {
        xdv.special(special);
    }
    xdv.set_rule(pt_to_sp(height), pt_to_sp(50.0)).eop();
    xdv.into_bytes()
}

#[test]
fn viewport_waits_for_its_page() {
    let mut host = Host::new();
    assert!(matches!(host.compile(0), Err(BackendError::Cancelled)));
    host.ship(1, 10.0);
    assert!(host.backend.has_pending_work());
    let output = host.compile(0).unwrap();
    assert_eq!((output.pages.len(), output.converged), (1, false));
    assert!(!host.backend.has_pending_work());
    assert!(matches!(host.compile(1), Err(BackendError::Cancelled)));
}

#[test]
fn only_pages_that_changed_are_updated_after_a_rewind() {
    let mut host = Host::new();
    host.ship(1, 10.0);
    host.stream.checkpoint();
    host.ship(2, 10.0);
    host.ship(3, 10.0);
    host.stream.finish(String::new());
    let output = host.converge();
    assert_eq!(output.updated_pages, [0, 1, 2]);
    assert!(output.converged);

    host.stream.rewind(1);
    host.ship(2, 20.0);
    let output = host.converge();
    assert_eq!(output.updated_pages, [1]);
    assert_eq!(output.pages.len(), 3, "page 3 stays until it is replaced");
    assert!(!output.converged);

    host.stream.finish(String::new());
    assert_eq!(
        host.converge().pages.len(),
        2,
        "the document is shorter now"
    );
}

#[test]
fn a_run_that_breaks_off_keeps_the_pages_after_it() {
    let mut host = Host::new();
    host.ship(1, 10.0);
    host.ship(2, 10.0);
    host.stream.finish(String::new());
    host.converge();

    host.stream.rewind(0);
    host.ship(1, 10.0);
    host.stream
        .finish("! Emergency stop.\nl.3 Hello\n".to_owned());
    let output = host.compile(1).unwrap();
    assert_eq!(output.pages.len(), 2);
    assert!(!output.converged);
    assert!(!output.diagnostics.is_empty());
}

#[test]
fn rewinding_without_a_checkpoint_is_an_error() {
    let mut host = Host::new();
    host.ship(1, 10.0);
    host.stream.rewind(1);
    let result = host
        .backend
        .converge_background(&host.vfs, &CancelToken::new());
    assert!(result.is_err());
}

#[test]
fn text_from_other_files_has_no_source_in_the_root_file() {
    let mut host = Host::new();
    let record = |tag: u32, path: &str| {
        // The origin of a sheet is one inch from the corner of the page.
        let v = pt_to_sp(100.0);
        format!("Input:{tag}:{path}\n{{1\n[{tag},3:0,{v}:0,0,0\nx{tag},3:0,{v}\n]\n}}1\n")
    };
    let start = "SyncTeX Version:1\nOutput:xdv\nMagnification:1000\nUnit:1\nX Offset:0\n\
                 Y Offset:0\nContent:\n";
    let toc = start.to_owned() + &record(1, "/work/./main.toc");
    host.stream.push_page(page(1, 10.0), toc.into_bytes());
    let output = host.converge();
    assert!(output.pages[0].items.iter().all(|i| i.span.is_detached()));

    let mut host = Host::new();
    let main = start.to_owned() + &record(1, "/work/./main.tex");
    host.stream.push_page(page(1, 10.0), main.into_bytes());
    let output = host.converge();
    let span = output.pages[0].items[0].span;
    assert!(!span.is_detached());
    assert!(host.backend.span_table(host.root).is_some());
}

#[test]
fn a_rewind_replaces_pages_that_were_never_taken() {
    // Rewinds to a checkpoint that still waits in the queue, and to one from before it.
    for (rewind_to, kept) in [(2, vec![10.0, 11.0]), (1, vec![10.0])] {
        let mut host = Host::new();
        host.ship(1, 10.0);
        host.stream.checkpoint();
        host.converge();
        host.ship(2, 11.0);
        host.stream.checkpoint();
        host.ship(3, 12.0);
        host.stream.rewind(rewind_to);
        let mut heights = kept;
        for height in [20.0, 21.0] {
            heights.push(height);
            host.ship(i32::try_from(heights.len()).unwrap(), height);
        }
        host.stream.finish(String::new());
        let edited = host.converge();

        let mut fresh = Host::new();
        for (number, height) in (1..).zip(heights) {
            fresh.ship(number, height);
        }
        fresh.stream.finish(String::new());
        let expected = fresh.converge();
        let hashes = |output: &CompileOutput| -> Vec<_> {
            output
                .pages
                .iter()
                .map(|page| page.content_hash())
                .collect()
        };
        assert_eq!(hashes(&edited), hashes(&expected), "rewind to {rewind_to}");
        assert!(edited.converged);
    }
}

#[test]
fn a_cancelled_translation_continues_where_it_stopped() {
    let mut host = Host::new();
    host.ship(1, 10.0);
    host.ship(2, 20.0);
    host.stream
        .finish("Output written on main.xdv (2 pages).".to_owned());
    let cancel = CancelToken::new();
    cancel.cancel();
    let result = host.backend.converge_background(&host.vfs, &cancel);
    assert!(matches!(result, Err(BackendError::Cancelled)));
    assert!(host.backend.has_pending_work());
    let output = host.converge();
    assert_eq!((output.pages.len(), output.converged), (2, true));
}

#[test]
fn a_page_with_too_many_items_is_cut_off() {
    let mut host = Host::new();
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "stream");
    xdv.bop(1).down4(pt_to_sp(100.0));
    for _ in 0..500_010 {
        xdv.set_rule(1000, 1000);
    }
    xdv.eop();
    host.stream.push_page(xdv.into_bytes(), Vec::new());
    let output = host.converge();
    assert_eq!(output.pages[0].items.len(), 500_000);
    assert!(
        output.diagnostics[0]
            .message
            .contains("more than 500000 items")
    );
}

fn messages(output: &CompileOutput) -> Vec<&str> {
    output
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect()
}

#[test]
fn translator_warnings_follow_the_pages_through_rewinds() {
    const FORM: &str = "pdf:put @catalog <</AcroForm @aform>>";
    const LAYER: &str = "pdf:put @catalog <</OCProperties<<>>>>";
    const FORMS: &str = "page 2: form fields are not supported yet";
    const LAYERS: &str = "page 3: PDF layers are not supported; all layers are always shown";
    let mut host = Host::new();
    let ship = |host: &Host, number, specials: &[&str]| {
        host.stream
            .push_page(page_with(number, 10.0, specials), Vec::new());
    };
    ship(&host, 1, &[]);
    host.stream.checkpoint();
    ship(&host, 2, &[FORM]);
    ship(&host, 3, &[FORM, LAYER]);
    host.stream.finish(String::new());
    assert_eq!(messages(&host.converge()), [FORMS, LAYERS]);

    // Typeset again, the same special is reported once.
    host.stream.rewind(1);
    ship(&host, 2, &[FORM]);
    assert_eq!(messages(&host.converge()), [FORMS, LAYERS]);

    // The form is gone from page 2; page 3 is not reached yet.
    host.stream.rewind(1);
    ship(&host, 2, &[]);
    assert_eq!(messages(&host.converge()), [LAYERS]);

    ship(&host, 3, &[]);
    host.stream.finish(String::new());
    assert_eq!(messages(&host.converge()), Vec::<&str>::new());
}

#[test]
fn bookmarks_and_destinations_follow_the_pages_through_rewinds() {
    const SECOND: &str = "pdf:out [] 2 <</Title(Second)/A<</S/GoTo/D(b)>>>>";
    const DEST: &str = "pdf:dest (b) [@thispage /XYZ @xpos @ypos null]";
    let mut host = Host::new();
    let ship = |host: &Host, number, specials: &[&str]| {
        host.stream
            .push_page(page_with(number, 10.0, specials), Vec::new());
    };
    let titles = |output: &CompileOutput| -> Vec<(String, u32)> {
        let outline = output.properties.outline.iter();
        outline.map(|i| (i.title.clone(), i.level)).collect()
    };
    let named = |title: &str, level| (title.to_owned(), level);
    ship(
        &host,
        1,
        &[
            "pdf:docinfo <</Title(T)>>",
            "pdf:docview <</PageMode/UseOutlines>>",
            "pdf:put @catalog <</PageLabels<</Nums[0<</S/r>>]>>>>",
            "pdf:out [-] 1 <</Title(First)>>",
        ],
    );
    host.stream.checkpoint();
    ship(&host, 2, &[]);
    ship(&host, 3, &[DEST, SECOND]);
    host.stream.finish(String::new());
    let first = host.converge();
    assert_eq!(titles(&first), [named("First", 0), named("Second", 1)]);
    assert_eq!(first.properties.info.title.as_deref(), Some("T"));
    assert!(first.properties.show_outline);
    assert_eq!(first.properties.page_labels.len(), 1);
    assert_eq!(first.properties.destinations["b"].0, 2);
    assert!(first.diagnostics.is_empty());
    assert!(Arc::ptr_eq(&host.converge().properties, &first.properties));

    // Page 3 is not reached yet, so its bookmark stays.
    host.stream.rewind(1);
    ship(&host, 2, &["pdf:out [] 2 <</Title(New)>>"]);
    let partial = host.compile(1).unwrap();
    let all = [named("First", 0), named("New", 1), named("Second", 1)];
    assert_eq!(titles(&partial), all);

    // It moves to page 4 with everything on its page.
    ship(&host, 3, &[]);
    ship(&host, 4, &[DEST, SECOND]);
    host.stream.finish(String::new());
    let moved = host.converge();
    assert_eq!(titles(&moved), all);
    assert_eq!(moved.properties.destinations["b"].0, 3);

    host.stream.rewind(1);
    host.stream.finish(String::new());
    let short = host.converge();
    assert_eq!(titles(&short), [named("First", 0)]);
    assert!(short.properties.destinations.is_empty());
}
