//! Limits of the host, tested with small engines written by hand.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use hlx_backend::CancelToken;
use hlx_vfs::Vfs;
use wasmtime::Module;

use crate::bundle::tests::bundle;
use crate::config::Limits;
use crate::error::WasmTexError;
use crate::host::HostState;
use crate::project::Project;
use crate::runtime::{Outcome, Runtime};
use crate::{ModuleCache, WasmTexConfig};

/// Imports and helpers that the test engines share. A buffer descriptor is at address 16, a result
/// at 24, and data from 1024.
const PRELUDE: &str = r#"
    (import "hlx" "open" (func $open (param i32 i32 i32) (result i32)))
    (import "hlx" "stat" (func $stat (param i32 i32) (result i32)))
    (import "hlx" "unlink" (func $unlink (param i32) (result i32)))
    (import "hlx" "safe_point" (func $safe_point (param i32)))
    (import "env" "popen" (func $popen (param i32) (result i32)))
    (import "env" "_emscripten_system" (func $system (param i32) (result i32)))
    (import "wasi_snapshot_preview1" "fd_read"
        (func $read (param i32 i32 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "fd_write"
        (func $write (param i32 i32 i32 i32) (result i32)))
    (import "wasi_snapshot_preview1" "clock_time_get"
        (func $clock (param i32 i64 i32) (result i32)))
    (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
    (memory (export "memory") 1)
    (data (i32.const 100) "main.tex\00")
    (data (i32.const 120) "/etc/passwd\00")
    (data (i32.const 140) "../../etc/passwd\00")
    (data (i32.const 160) "/texmf/tex/a.sty\00")
    (data (i32.const 180) "out.txt\00")
    (data (i32.const 200) "rm main.tex && uname > out.txt\00")
    (data (i32.const 240) "cat main.tex\00")
    (data (i32.const 260) "/dev/null\00")
    (func $buffer (param $address i32) (param $length i32)
        (i32.store (i32.const 16) (local.get $address))
        (i32.store (i32.const 20) (local.get $length)))
    (func $recurse (param $depth i32)
        (call $recurse (i32.add (local.get $depth) (i32.const 1)))
        (i32.store (i32.const 1024) (local.get $depth)))
    ;; Exits with the first byte of a file, or with the negative error number.
    (func $exit_with_byte (param $name i32) (local $fd i32)
        (local.set $fd (call $open (local.get $name) (i32.const 0) (i32.const 0)))
        (if (i32.lt_s (local.get $fd) (i32.const 0))
            (then (call $exit (local.get $fd))))
        (call $buffer (i32.const 1024) (i32.const 1))
        (drop (call $read (local.get $fd) (i32.const 16) (i32.const 1) (i32.const 24)))
        (call $exit (i32.load8_u (i32.const 1024))))
"#;

fn runtime() -> Runtime {
    let mut files = bundle("macros").0;
    // Stands in for XeTeX.
    files
        .0
        .insert("xetex-exnref.wasm".to_owned(), b"\0asm\x01\0\0\0".to_vec());
    let mut config = WasmTexConfig::with_bundle(Arc::new(files));
    config.module_cache = ModuleCache::Off;
    Runtime::load(&config).unwrap()
}

fn run_with(body: &str, limits: Limits, cancel: &CancelToken) -> Outcome {
    let runtime = runtime();
    let code = format!("(module {PRELUDE} (func (export \"_start\") {body}))");
    let module = Module::new(runtime.xetex().engine(), code).unwrap();
    let mut vfs = Vfs::new();
    vfs.mount_file("main.tex", b"A".to_vec()).unwrap();
    let project = Arc::new(Mutex::new(Project::new(
        vfs,
        "main.tex".to_owned(),
        Arc::default(),
    )));
    let tree = Arc::clone(&runtime.tree);
    let state = HostState::new(Vec::new(), 86_400, limits, project, tree, None);
    let (mut store, instance) = runtime.instantiate(&module, state).unwrap();
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .unwrap();
    store.data_mut().watchdog.resume(cancel);
    runtime.run(&mut store, move |store| start.call(store, ()))
}

fn run(body: &str) -> Outcome {
    run_with(body, Limits::default(), &CancelToken::new())
}

fn failure(body: &str, limits: Limits) -> WasmTexError {
    match run_with(body, limits, &CancelToken::new()) {
        Outcome::Failed(error) => error,
        outcome => panic!("{body} ended with {outcome:?}"),
    }
}

fn exit_status(body: &str) -> i32 {
    match run(body) {
        Outcome::Exited(status) => status,
        outcome => panic!("{body} ended with {outcome:?}"),
    }
}

#[test]
fn endless_loops_end() {
    let stall = Limits {
        stall: Duration::from_millis(100),
        ..Limits::default()
    };
    let start = Instant::now();
    assert!(matches!(
        failure("(loop (br 0))", stall),
        WasmTexError::Stalled
    ));
    let pass = Limits {
        pass: Duration::from_millis(100),
        ..Limits::default()
    };
    assert!(matches!(
        failure("(loop (br 0))", pass),
        WasmTexError::TimeLimit { .. }
    ));
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_cancelled_engine_that_does_not_react_is_stopped() {
    let cancel = CancelToken::new();
    let remote = cancel.clone();
    let timer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        remote.cancel();
    });
    let outcome = run_with("(loop (br 0))", Limits::default(), &cancel);
    assert!(matches!(outcome, Outcome::Aborted));
    timer.join().unwrap();
}

#[test]
fn memory_and_stack_are_limited() {
    let limits = || Limits {
        memory: 1 << 20,
        ..Limits::default()
    };
    // An engine that is refused memory gives up in one way or another.
    let error = failure(
        "(if (i32.eq (memory.grow (i32.const 1000)) (i32.const -1)) (then (unreachable)))",
        limits(),
    );
    assert!(matches!(error, WasmTexError::MemoryLimit { .. }), "{error}");
    // 15 more pages are within the limit.
    let error = failure(
        "(if (i32.eq (memory.grow (i32.const 15)) (i32.const 1)) (then (unreachable)))",
        limits(),
    );
    assert!(matches!(error, WasmTexError::Crashed(_)), "{error}");
    let error = failure("(call $recurse (i32.const 0))", limits());
    assert_eq!(
        error.to_string(),
        WasmTexError::Crashed("the document nests too deeply".to_owned()).to_string()
    );
}

#[test]
fn output_is_limited() {
    let limits = Limits {
        output: 100_000,
        ..Limits::default()
    };
    let error = failure(
        "(local $fd i32)
         (local.set $fd (call $open (i32.const 180) (i32.const 1) (i32.const 0)))
         (call $buffer (i32.const 1024) (i32.const 1000))
         (loop
            (drop (call $write (local.get $fd) (i32.const 16) (i32.const 1) (i32.const 24)))
            (br 0))",
        limits,
    );
    assert!(matches!(
        error,
        WasmTexError::OutputLimit { limit: 100_000 }
    ));
}

#[test]
fn only_the_project_and_the_tex_tree_exist() {
    let read = |name: i32| exit_status(&format!("(call $exit_with_byte (i32.const {name}))"));
    assert_eq!(read(100), i32::from(b'A'));
    assert_eq!(read(160), i32::from(b'm'));
    assert_eq!(read(120), -44);
    assert_eq!(read(140), -44);
    let stat = "(call $exit (call $stat (i32.const 120) (i32.const 24)))";
    assert_eq!(exit_status(stat), 0);
    // Files of the project cannot be deleted, and there are no other programs.
    assert_eq!(
        exit_status("(call $exit (call $unlink (i32.const 100)))"),
        -63
    );
    assert_eq!(
        exit_status("(call $exit (call $popen (i32.const 100)))"),
        -52
    );
}

#[test]
fn commands_work_on_the_files_of_the_run() {
    let run = |name: i32| format!("(call $system (i32.const {name}))");
    // The project's own file stays, and the output has what `uname` says.
    let code = format!("(drop {}) (call $exit_with_byte (i32.const 180))", run(200));
    assert_eq!(exit_status(&code), i32::from(b'L'));
    let code = format!("(drop {}) (call $exit_with_byte (i32.const 100))", run(200));
    assert_eq!(exit_status(&code), i32::from(b'A'));
    let exit = |call: &str| exit_status(&format!("(call $exit {call})"));
    assert_eq!(exit(&run(200)), 0);
    // There is a shell, but no such program.
    assert_eq!(exit(&run(0)), 1);
    assert_eq!(exit(&run(240)), 127 << 8);
    // Packages look for this file, which is empty.
    let open = "(call $open (i32.const 260) (i32.const 0) (i32.const 0))";
    assert_eq!(exit(open), 3);
}

#[test]
fn names_of_files_count_as_output() {
    // Writes four letters into the name of a file, which is then made, or only looked for.
    let name = "(i32.store (i32.const 180) (i32.add (i32.const 0x41414141) (local.get $n)))
        (local.set $n (i32.add (local.get $n) (i32.const 1)))";
    let make = "(call $open (i32.const 180) (i32.const 1) (i32.const 0))";
    let look = "(call $stat (i32.const 180) (i32.const 24))";
    let code = |call: &str| {
        format!(
            "(local $n i32) (loop {name} (drop {call}) (br_if 0 (i32.lt_u (local.get $n) (i32.const 2000))))"
        )
    };
    let limits = Limits {
        output: 1 << 20,
        ..Limits::default()
    };
    for call in [make, look] {
        assert!(matches!(
            failure(&code(call), limits.clone()),
            WasmTexError::OutputLimit { .. }
        ));
    }
}

#[test]
fn too_many_open_files_are_an_ordinary_error() {
    let body = "(local $fd i32)
        (loop
            (local.set $fd (call $open (i32.const 160) (i32.const 0) (i32.const 0)))
            (br_if 0 (i32.gt_s (local.get $fd) (i32.const 0))))
        (call $exit (local.get $fd))";
    assert_eq!(exit_status(body), -33);
}

#[test]
fn the_clock_stands_still() {
    let hours = "(drop (call $clock (i32.const 0) (i64.const 0) (i32.const 24)))
                 (call $exit (i32.wrap_i64
                    (i64.div_u (i64.load (i32.const 24)) (i64.const 3600000000000))))";
    assert_eq!(exit_status(hours), 24);
}

#[test]
fn wrong_addresses_are_errors() {
    for body in [
        "(drop (call $open (i32.const -1) (i32.const 0) (i32.const 0)))",
        "(drop (call $stat (i32.const 100) (i32.const 65534)))",
        // A name that never ends.
        "(memory.fill (i32.const 1024) (i32.const 65) (i32.const 60000))
         (drop (call $open (i32.const 1024) (i32.const 0) (i32.const 0)))",
        // Buffers, and lists of buffers, outside the memory.
        "(call $buffer (i32.const 65000) (i32.const 1000))
         (drop (call $write (i32.const 1) (i32.const 16) (i32.const 1) (i32.const 24)))",
        "(call $buffer (i32.const -2) (i32.const -1))
         (drop (call $write (i32.const 1) (i32.const 16) (i32.const 1) (i32.const 24)))",
        "(drop (call $write (i32.const 1) (i32.const 65532) (i32.const 1) (i32.const 24)))",
        "(drop (call $write (i32.const 1) (i32.const 16) (i32.const -1) (i32.const 24)))",
        // Safe points need functions that this engine does not have.
        "(call $safe_point (i32.const 3))",
        // An engine has to exit.
        "",
    ] {
        let error = failure(body, Limits::default());
        assert!(
            matches!(error, WasmTexError::Protocol(_)),
            "{body}: {error}"
        );
    }
    assert!(matches!(
        failure("(unreachable)", Limits::default()),
        WasmTexError::Crashed(_)
    ));
}
