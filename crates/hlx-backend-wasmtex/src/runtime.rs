//! Compiled engines and the clock that interrupts them.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use wasmtime::{Cache, CacheConfig, Config, Engine, Instance, Module, Store, Trap, UpdateDeadline};

use crate::biber::Loaded;
use crate::bundle::{BundleSource, TexTree};
use crate::config::{ModuleCache, WasmTexConfig};
use crate::error::WasmTexError;
use crate::format::TexFormat;
use crate::host::{self, HostState, Signal};

/// Time between two looks at the limits while an engine runs.
pub(crate) const TICK: Duration = Duration::from_millis(20);

/// Stack that WebAssembly may use. TeX calls itself for nested boxes and macros.
const WASM_STACK: usize = 16 << 20;
/// Stack of the threads on which engines run. The host's functions need a part of it.
const THREAD_STACK: usize = WASM_STACK + (4 << 20);

/// TeX files and engines, ready for use.
pub(crate) struct Runtime {
    engine: Engine,
    source: Arc<dyn BundleSource>,
    pub(crate) tree: Arc<TexTree>,
    xetex: Module,
    /// Compiled for the first document that needs it; `None` if the bundle has no pdfTeX.
    pdftex: OnceLock<Option<Module>>,
    /// Compiled for the first document that needs it; `None` if the bundle has no LuaHBTeX.
    luahbtex: OnceLock<Option<Module>>,
    /// Compiled for the first document that needs it.
    bibtex: OnceLock<Module>,
    /// Compiled for the first document that needs it; `None` if the bundle does not have it.
    makeindex: OnceLock<Option<Module>>,
    /// Compiled for the first document that needs it; `None` if the bundle does not have it.
    biber: OnceLock<Option<Module>>,
    /// Python with Pygments, compiled for the first document that needs it; `None` if the bundle does
    /// not have it.
    pygments: OnceLock<Option<Pygments>>,
    /// Set by the first run of Biber.
    pub(crate) loaded_biber: OnceLock<Loaded>,
    ticker: Ticker,
}

/// The highlighter for code, see `tools/pygments-wasm`.
pub(crate) struct Pygments {
    pub(crate) python: Module,
    /// `python.zip`, with Pygments and the modules of Python that it needs.
    pub(crate) library: Arc<[u8]>,
}

/// How a call into an engine ended.
#[derive(Debug)]
pub(crate) enum Outcome {
    Paused,
    Aborted,
    Exited(i32),
    Failed(WasmTexError),
}

impl Runtime {
    pub(crate) fn load(config: &WasmTexConfig) -> Result<Self, WasmTexError> {
        let setup_error = |error: wasmtime::Error| WasmTexError::EngineRejected {
            name: "Wasmtime".to_owned(),
            reason: format!("{error:#}"),
        };
        let engine = engine_config(&config.module_cache).and_then(|config| Engine::new(&config));
        let engine = engine.map_err(setup_error)?;
        // The index is large, and so is the engine.
        let (tree, xetex) = thread::scope(|scope| {
            let xetex = scope.spawn(|| compile(&engine, config.bundle.as_ref(), "xetex"));
            let tree = TexTree::load(Arc::clone(&config.bundle));
            let xetex = xetex.join().unwrap_or_else(|_| {
                Err(WasmTexError::EngineRejected {
                    name: "xetex.wasm".to_owned(),
                    reason: "the compiler panicked".to_owned(),
                })
            });
            (tree, xetex)
        });
        Ok(Self {
            source: Arc::clone(&config.bundle),
            tree: Arc::new(tree?),
            xetex: xetex?,
            pdftex: OnceLock::new(),
            luahbtex: OnceLock::new(),
            bibtex: OnceLock::new(),
            makeindex: OnceLock::new(),
            biber: OnceLock::new(),
            pygments: OnceLock::new(),
            loaded_biber: OnceLock::new(),
            ticker: Ticker::start(engine.clone())?,
            engine,
        })
    }

    pub(crate) fn xetex(&self) -> &Module {
        &self.xetex
    }

    /// Returns `None` if the bundle has no pdfTeX, or no format for it.
    pub(crate) fn pdftex(&self) -> Result<Option<&Module>, WasmTexError> {
        self.with_format(&self.pdftex, "pdftex", TexFormat::PdfTex)
    }

    /// Whether the bundle has what documents for dvips need.
    pub(crate) fn has_latex(&self) -> Result<bool, WasmTexError> {
        Ok(self.pdftex()?.is_some() && self.tree.has_format(TexFormat::Latex)?)
    }

    /// Returns `None` if the bundle has no LuaHBTeX, or no format for it.
    pub(crate) fn luahbtex(&self) -> Result<Option<&Module>, WasmTexError> {
        self.with_format(&self.luahbtex, "luahbtex", TexFormat::LuaLatex)
    }

    fn with_format<'a>(
        &self,
        cell: &'a OnceLock<Option<Module>>,
        name: &str,
        format: TexFormat,
    ) -> Result<Option<&'a Module>, WasmTexError> {
        if let Some(module) = cell.get() {
            return Ok(module.as_ref());
        }
        let module = if self.tree.has_format(format)? {
            compile_optional(&self.engine, self.source.as_ref(), name)?
        } else {
            None
        };
        Ok(cell.get_or_init(|| module).as_ref())
    }

    pub(crate) fn bibtex(&self) -> Result<&Module, WasmTexError> {
        if let Some(module) = self.bibtex.get() {
            return Ok(module);
        }
        let module = compile(&self.engine, self.source.as_ref(), "bibtex")?;
        Ok(self.bibtex.get_or_init(|| module))
    }

    /// Returns `None` if the bundle has no MakeIndex.
    pub(crate) fn makeindex(&self) -> Result<Option<&Module>, WasmTexError> {
        if let Some(module) = self.makeindex.get() {
            return Ok(module.as_ref());
        }
        let module = compile_optional(&self.engine, self.source.as_ref(), "makeindex")?;
        Ok(self.makeindex.get_or_init(|| module).as_ref())
    }

    /// Returns `None` if the bundle has no Biber.
    pub(crate) fn biber(&self) -> Result<Option<&Module>, WasmTexError> {
        if let Some(module) = self.biber.get() {
            return Ok(module.as_ref());
        }
        let module = compile_optional(&self.engine, self.source.as_ref(), "biber")?;
        Ok(self.biber.get_or_init(|| module).as_ref())
    }

    /// Returns `None` if the bundle has no Pygments.
    pub(crate) fn pygments(&self) -> Result<Option<&Pygments>, WasmTexError> {
        if let Some(pygments) = self.pygments.get() {
            return Ok(pygments.as_ref());
        }
        let library = self.source.read("python.zip")?;
        let pygments =
            match library {
                Some(library) => compile_optional(&self.engine, self.source.as_ref(), "python")?
                    .map(|python| Pygments {
                        python,
                        library: Arc::from(library),
                    }),
                None => None,
            };
        Ok(self.pygments.get_or_init(|| pygments).as_ref())
    }

    /// Prepares a new instance of `module` without running it.
    pub(crate) fn instantiate(
        &self,
        module: &Module,
        state: HostState,
    ) -> Result<(Store<HostState>, Instance), WasmTexError> {
        instantiate(&self.engine, module, state)
    }

    /// Runs an engine until it exits, pauses or reaches a limit.
    pub(crate) fn run(
        &self,
        store: &mut Store<HostState>,
        call: impl FnOnce(&mut Store<HostState>) -> wasmtime::Result<()> + Send,
    ) -> Outcome {
        let _ticking = self.ticker.tick();
        run(store, call)
    }
}

fn engine_config(cache: &ModuleCache) -> wasmtime::Result<Config> {
    let mut config = Config::new();
    config
        .wasm_exceptions(true)
        .wasm_function_references(true)
        .wasm_gc(true)
        .wasm_simd(true)
        .max_wasm_stack(WASM_STACK)
        // Not used here, but Wasmtime wants it to be larger.
        .async_stack_size(THREAD_STACK)
        .epoch_interruption(true);
    let cache_config = match cache {
        ModuleCache::Off => None,
        ModuleCache::User => Some(CacheConfig::new()),
        ModuleCache::Directory(directory) => {
            let mut config = CacheConfig::new();
            config.with_directory(directory);
            Some(config)
        }
    };
    if let Some(cache) = cache_config {
        // Without a usable directory, engines are compiled again every time.
        config.cache(Cache::new(cache).ok());
    }
    Ok(config)
}

/// Compiles the engine `name`. A variant for runtimes that only know the final form of WebAssembly
/// exceptions, as Wasmtime does, comes first; web browsers get the other one.
fn compile(engine: &Engine, source: &dyn BundleSource, name: &str) -> Result<Module, WasmTexError> {
    let mut file = format!("{name}-exnref.wasm");
    let mut bytes = source.read(&file)?;
    if bytes.is_none() {
        file = format!("{name}.wasm");
        bytes = source.read(&file)?;
    }
    let bytes = bytes.ok_or_else(|| WasmTexError::BundleFileMissing {
        name: format!("{name}-exnref.wasm"),
        location: source.location(),
    })?;
    Module::from_binary(engine, &bytes).map_err(|error| {
        let mut reason = format!("{error:#}");
        if reason.contains("legacy") {
            reason.push_str(
                "; convert it with `wasm-opt --translate-to-exnref`, as \
                 tools/xetex-wasm/build-engine.sh does",
            );
        }
        WasmTexError::EngineRejected { name: file, reason }
    })
}

/// Compiles the program `name`, or returns `None` if the bundle does not have it.
fn compile_optional(
    engine: &Engine,
    source: &dyn BundleSource,
    name: &str,
) -> Result<Option<Module>, WasmTexError> {
    match compile(engine, source, name) {
        Ok(module) => Ok(Some(module)),
        Err(WasmTexError::BundleFileMissing { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

fn instantiate(
    engine: &Engine,
    module: &Module,
    state: HostState,
) -> Result<(Store<HostState>, Instance), WasmTexError> {
    let mut store = Store::new(engine, state);
    store.limiter(|state| &mut state.limiter);
    store.epoch_deadline_callback(|mut state| {
        state.data_mut().tick()?;
        Ok(UpdateDeadline::Continue(1))
    });
    store.set_epoch_deadline(1);
    let prepare = |store: &mut Store<HostState>| {
        let instance = host::linker(module)?.instantiate(&mut *store, module)?;
        let memory = instance
            .get_memory(&mut *store, "memory")
            .ok_or_else(|| host::protocol_error("it exports no memory"))?;
        host::set_memory(store, memory);
        Ok(instance)
    };
    let instance = prepare(&mut store).map_err(|error| failure(error, Some(&store)))?;
    Ok((store, instance))
}

/// Runs `call` on a thread of its own, since the stack of the caller's may be small.
fn run(
    store: &mut Store<HostState>,
    call: impl FnOnce(&mut Store<HostState>) -> wasmtime::Result<()> + Send,
) -> Outcome {
    store.set_epoch_deadline(1);
    let result = thread::scope(|scope| {
        let store = AssertUnwindSafe(&mut *store);
        let thread = thread::Builder::new()
            .name("hlx-wasm-tex".to_owned())
            .stack_size(THREAD_STACK)
            .spawn_scoped(scope, move || {
                let AssertUnwindSafe(store) = store;
                call(store)
            });
        match thread {
            Ok(thread) => thread
                .join()
                .unwrap_or_else(|_| Err(crash("its host panicked"))),
            Err(error) => Err(crash(&format!("its thread did not start: {error}"))),
        }
    });
    store.data_mut().watchdog.pause();
    let error = match result {
        Ok(()) => return Outcome::Failed(protocol("it returned without exiting")),
        Err(error) => error,
    };
    match error.downcast::<Signal>() {
        Ok(Signal::Pause) => Outcome::Paused,
        Ok(Signal::Abort) => Outcome::Aborted,
        Ok(Signal::Exit(status)) => Outcome::Exited(status),
        Ok(Signal::Fault(error)) => Outcome::Failed(error),
        Err(error) => Outcome::Failed(failure(error, Some(store))),
    }
}

fn crash(reason: &str) -> wasmtime::Error {
    Signal::Fault(WasmTexError::Crashed(reason.to_owned())).into()
}

fn protocol(message: &str) -> WasmTexError {
    WasmTexError::Protocol(message.to_owned())
}

/// Describes an error that did not come from the host.
pub(crate) fn failure(error: wasmtime::Error, store: Option<&Store<HostState>>) -> WasmTexError {
    let error = match error.downcast::<Signal>() {
        Ok(Signal::Fault(error)) => return error,
        Ok(signal) => return WasmTexError::Crashed(signal.to_string()),
        Err(error) => error,
    };
    if let Some(store) = store.filter(|store| store.data().limiter.denied) {
        let limit = store.data().limits.memory;
        return WasmTexError::MemoryLimit { limit };
    }
    match error.downcast_ref::<Trap>() {
        Some(Trap::StackOverflow) => {
            WasmTexError::Crashed("the document nests too deeply".to_owned())
        }
        Some(trap) => WasmTexError::Crashed(trap.to_string()),
        None => WasmTexError::Crashed(format!("{error:#}")),
    }
}

/// Thread that advances the epoch of an [`Engine`] while something runs, so that the limits are
/// checked even if TeX never calls its host.
struct Ticker {
    shared: Arc<TickerShared>,
}

#[derive(Default)]
struct TickerShared {
    state: Mutex<TickerState>,
    changed: Condvar,
}

#[derive(Default)]
struct TickerState {
    running: usize,
    closed: bool,
}

impl TickerShared {
    fn lock(&self) -> MutexGuard<'_, TickerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Ticker {
    fn start(engine: Engine) -> Result<Self, WasmTexError> {
        let shared = Arc::new(TickerShared::default());
        let ticker = Self {
            shared: Arc::clone(&shared),
        };
        thread::Builder::new()
            .name("hlx-wasm-tex-clock".to_owned())
            .spawn(move || {
                loop {
                    let mut state = shared.lock();
                    while state.running == 0 && !state.closed {
                        state = shared
                            .changed
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                    if state.closed {
                        return;
                    }
                    drop(state);
                    thread::sleep(TICK);
                    engine.increment_epoch();
                }
            })
            .map_err(|error| WasmTexError::Crashed(format!("its clock did not start: {error}")))?;
        Ok(ticker)
    }

    fn tick(&self) -> Ticking<'_> {
        self.shared.lock().running += 1;
        self.shared.changed.notify_one();
        Ticking(&self.shared)
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_one();
    }
}

struct Ticking<'a>(&'a TickerShared);

impl Drop for Ticking<'_> {
    fn drop(&mut self) {
        self.0.lock().running -= 1;
    }
}
