//! The course of a session, with small stand-ins for XeTeX and BibTeX.

use std::thread;
use std::time::Duration;

use hlx_vfs::FileId;

use super::*;
use crate::bundle::tests::bundle;
use crate::config::ModuleCache;

const LOG: &str = "Output written on main.xdv (1 page).";

/// Takes a checkpoint at the start of the document, writes an `.aux` file with citations and a log,
/// and exits.
fn xetex(log: &str, status: i32) -> String {
    let functions = [
        ("hlx_stack", "(result i32)", "(i32.const 0)"),
        ("hlx_restore_stack", "(param i32)", ""),
        ("hlx_resume", "", "(call $rest)"),
        ("hlx_flush", "", ""),
        (
            "hlx_positions",
            "",
            "(call $position (i32.const 3) (i32.const 0))",
        ),
        ("hlx_heap_end", "(result i32)", "(i32.const 65536)"),
        ("hlx_pending_dvi", "(param i32)", ""),
        ("hlx_keep_copy", "(param i32)", ""),
        (
            "hlx_used_ranges",
            "(param i32 i32) (result i32)",
            "(i32.store offset=4 (local.get 1) (i32.const 65536)) (i32.const 1)",
        ),
        (
            "hlx_changed_pages",
            "(param i32 i32 i32) (result i32)",
            "(i32.const 0)",
        ),
        // Takes a few steps, as a real engine does, so that the clock has a look at it.
        (
            "hlx_written_pages",
            "(param i32) (result i32)",
            "(loop (local.set 0 (i32.sub (local.get 0) (i32.const 1)))
                (br_if 0 (i32.gt_s (local.get 0) (i32.const 0)))) (i32.const 0)",
        ),
    ];
    let functions =
        functions.map(|(name, kind, body)| format!("(func (export \"{name}\") {kind} {body})\n"));
    let aux = "\\citation{a}\n\\bibdata{refs}\n";
    format!(
        r#"(module
            (import "hlx" "open" (func $open (param i32 i32 i32) (result i32)))
            (import "hlx" "position" (func $position (param i32 i32)))
            (import "hlx" "safe_point" (func $safe_point (param i32)))
            (import "wasi_snapshot_preview1" "fd_write"
                (func $write (param i32 i32 i32 i32) (result i32)))
            (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
            (memory (export "memory") 2)
            (data (i32.const 100) "main.tex\00")
            (data (i32.const 120) "main.aux\00")
            (data (i32.const 140) "main.log\00")
            (data (i32.const 200) {aux:?})
            (data (i32.const 300) {log:?})
            (func $save (param $name i32) (param $address i32) (param $length i32)
                (i32.store (i32.const 16) (local.get $address))
                (i32.store (i32.const 20) (local.get $length))
                (drop (call $write
                    (call $open (local.get $name) (i32.const 1) (i32.const 0))
                    (i32.const 16) (i32.const 1) (i32.const 24))))
            (func $rest
                (call $save (i32.const 120) (i32.const 200) (i32.const {}))
                (call $save (i32.const 140) (i32.const 300) (i32.const {}))
                (call $exit (i32.const {status})))
            (func (export "_start")
                (drop (call $open (i32.const 100) (i32.const 0) (i32.const 0)))
                (call $safe_point (i32.const 1))
                (call $rest))
            {})"#,
        aux.len(),
        log.len(),
        functions.concat(),
    )
}

/// Runs forever if `refs.bib` starts with `L`, and writes a `.bbl` file otherwise.
const BIBTEX: &str = r#"(module
    (import "hlx" "open" (func $open (param i32 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "fd_read"
        (func $read (param i32 i32 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "fd_write"
        (func $write (param i32 i32 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
    (memory (export "memory") 1)
    (data (i32.const 100) "refs.bib\00")
    (data (i32.const 120) "main.bbl\00")
    (func (export "_start")
        (i32.store (i32.const 16) (i32.const 200))
        (i32.store (i32.const 20) (i32.const 1))
        (drop (call $read (call $open (i32.const 100) (i32.const 0) (i32.const 0))
            (i32.const 16) (i32.const 1) (i32.const 24)))
        (if (i32.eq (i32.load8_u (i32.const 200)) (i32.const 76)) (then (loop (br 0))))
        (drop (call $write (call $open (i32.const 120) (i32.const 1) (i32.const 0))
            (i32.const 16) (i32.const 1) (i32.const 24)))
        (call $exit (i32.const 0))))"#;

struct Test {
    vfs: Vfs,
    main: FileId,
    session: Session,
}

impl Test {
    fn new(engine: &str, bib: &str, stall: Duration) -> Self {
        let mut files = bundle("macros").0;
        for (name, code) in [
            ("xetex", engine),
            ("bibtex", BIBTEX),
            // Any program will do.
            ("makeindex", BIBTEX),
        ] {
            let code = wat(code);
            files.0.insert(format!("{name}-exnref.wasm"), code);
        }
        let mut config = WasmTexConfig::with_bundle(Arc::new(files));
        config.module_cache = ModuleCache::Off;
        config.limits.stall = stall;
        let mut vfs = Vfs::new();
        let source = b"\\begin{document} Text".to_vec();
        let main = vfs.mount_file("main.tex", source).unwrap();
        vfs.mount_file("refs.bib", bib.as_bytes().to_vec()).unwrap();
        let runtime = Arc::new(Runtime::load(&config).unwrap());
        let stream = TexPageStream::new();
        let session = Session::new(runtime, config, stream, &vfs, "main.tex").unwrap();
        Self { vfs, main, session }
    }

    fn run(&mut self) -> Progress {
        self.session.run(None, &CancelToken::new()).unwrap()
    }

    /// Runs, and cancels that after a moment.
    fn run_and_cancel(&mut self) -> Progress {
        let cancel = CancelToken::new();
        let remote = cancel.clone();
        let timer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            remote.cancel();
        });
        let progress = self.session.run(None, &cancel).unwrap();
        timer.join().unwrap();
        progress
    }

    fn generated(&self, path: &str) -> bool {
        lock(&self.session.project).read(path).unwrap().is_some()
    }
}

/// Translates the text form of WebAssembly.
fn wat(code: &str) -> Vec<u8> {
    wat::parse_str(code).unwrap()
}

#[test]
fn an_edit_after_a_long_pause_goes_back_to_a_checkpoint() {
    let mut test = Test::new(&xetex(LOG, 0), "x", Duration::from_millis(150));
    assert_eq!(test.run(), Progress::Reached);
    assert!(test.session.is_settled());
    thread::sleep(Duration::from_millis(400));
    test.vfs.apply_edit(test.main, 17..21, "Word").unwrap();
    let touched = BTreeSet::from(["main.tex".to_owned()]);
    test.session.update(&test.vfs, &touched).unwrap();
    assert_eq!(test.session.state, State::Resume);
    assert_eq!(test.session.restart_reason(), None);
    assert_eq!(test.run(), Progress::Reached);
}

#[test]
fn a_cancelled_bibtex_runs_again() {
    let mut test = Test::new(&xetex(LOG, 0), "Loop", Duration::from_secs(30));
    for _ in 0..2 {
        assert_eq!(test.run_and_cancel(), Progress::Cancelled);
        assert!(!test.session.is_idle() && !test.session.is_settled());
    }
    assert!(!test.generated("main.bbl"));
    test.vfs.mount_file("refs.bib", b"fine".to_vec()).unwrap();
    let touched = BTreeSet::from(["refs.bib".to_owned()]);
    test.session.update(&test.vfs, &touched).unwrap();
    assert_eq!(test.run(), Progress::Reached);
    assert!(test.session.is_settled() && test.generated("main.bbl"));
}

#[test]
fn a_cancelled_makeindex_runs_again() {
    let log = format!("runsystem(makeindex -o main.bbl main.aux)...disabled.\n{LOG}");
    let mut test = Test::new(&xetex(&log, 0), "Loop", Duration::from_secs(30));
    assert_eq!(test.run_and_cancel(), Progress::Cancelled);
    assert!(test.session.indexes.is_empty() && test.session.bibliography_input.is_none());
    // Lists that the document had before are still known, so that they can go.
    for output in ["main.bbl", "gone.ind"] {
        let job = Job {
            arguments: Vec::new(),
            input: "main.aux".to_owned(),
            output: output.to_owned(),
            transcript: String::new(),
            is_glossary: false,
        };
        lock(&test.session.project).write(output, b"old");
        let run = IndexRun {
            job,
            files: Vec::new(),
            sorted: Some(b"old".to_vec()),
            warnings: Vec::new(),
        };
        test.session.indexes.insert(output.to_owned(), run);
    }
    assert_eq!(test.run_and_cancel(), Progress::Cancelled);
    assert_eq!(test.session.indexes.len(), 2);
    test.vfs.mount_file("refs.bib", b"fine".to_vec()).unwrap();
    let touched = BTreeSet::from(["refs.bib".to_owned()]);
    test.session.update(&test.vfs, &touched).unwrap();
    assert_eq!(test.run(), Progress::Reached);
    assert!(test.session.is_settled());
    assert_eq!(test.session.indexes.len(), 1);
    assert!(!test.generated("gone.ind"));
}

#[test]
fn files_of_a_run_that_broke_off_are_not_used() {
    for (log, status, usable) in [
        (LOG, 0, true),
        ("No pages of output.", 0, true),
        ("No pages of output.", 1, false),
        (
            "./main.tex:1: Emergency stop.\nOutput written on x",
            1,
            false,
        ),
        (
            "!  ==> Fatal error occurred, no output PDF file produced!",
            1,
            false,
        ),
    ] {
        let mut test = Test::new(&xetex(log, status), "x", Duration::from_secs(30));
        assert_eq!(test.run(), Progress::Reached);
        assert!(test.session.is_idle());
        assert_eq!(test.generated("main.aux"), usable, "{log}");
    }
}

#[test]
fn the_end_of_the_terminal_output_is_kept() {
    let test = Test::new(&xetex(LOG, 0), "x", Duration::from_secs(30));
    let mut state = test.session.host_state(Vec::new(), None);
    for _ in 0..100_000 {
        state.print(b"many words\n");
    }
    state.print(&[b'x'; 1 << 20]);
    state.print(b"\nfatal: the reason\n");
    assert_eq!(state.last_words(), "fatal: the reason");
}

#[test]
fn text_does_not_decide_about_the_engine() {
    let lines = |source: &'static str| setup_lines(source.as_bytes()).collect::<Vec<_>>();
    let document = "\\documentclass{article}\nOne word.\n\\epsfig{file=a.ps}\n";
    assert_eq!(lines(document).len(), 2);
    assert_eq!(
        lines(document),
        lines("\\documentclass{article}\nTwo\nwords.\n\\epsfig{file=a.ps}\n")
    );
    assert_ne!(
        lines(document),
        lines("\\documentclass{article}\nOne word.\n%\\epsfig{file=a.ps}\n")
    );
}
