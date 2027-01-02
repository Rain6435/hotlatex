#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use hlx_backend_wasmtex::ENGINE_DATE;
use hlx_ffi::{
    HlxEngine, HlxStatus, HlxWasmTexConfig, hlx_engine_free, hlx_engine_new_wasmtex,
    hlx_last_error_message, hlx_wasmtex_config_default,
};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_path(label: &str) -> std::path::PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "hlx_wasmtex_ffi_{label}_{}_{id}",
        std::process::id()
    ))
}

fn last_error_string() -> String {
    // SAFETY: `hlx_last_error_message` always returns a valid null-terminated C string pointer.
    unsafe { CStr::from_ptr(hlx_last_error_message()) }
        .to_string_lossy()
        .into_owned()
}

#[test]
fn wasmtex_config_default_values() {
    let cfg = hlx_wasmtex_config_default();
    assert!(cfg.tex_dir.is_null());
    assert!(cfg.url.is_null());
    assert!(cfg.cache_dir.is_null());
    assert!(!cfg.has_date);
    assert_eq!(cfg.date, ENGINE_DATE);
    assert!(cfg.use_module_cache);
}

#[test]
fn wasmtex_new_rejects_null_out_engine() {
    // SAFETY: NULL `out_engine` is validated before dereferencing.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), ptr::null(), ptr::null_mut()) };
    assert_eq!(status, HlxStatus::HLX_ERR_NULL_PTR);
    assert!(last_error_string().contains("out_engine"));
}

#[test]
fn wasmtex_new_rejects_invalid_utf8_fields() {
    let invalid = [0xff_u8, 0xfe_u8, 0x00_u8];
    let invalid_ptr = invalid.as_ptr().cast();
    let mut engine: *mut HlxEngine = ptr::null_mut();

    for field in ["tex_dir", "url", "cache_dir"] {
        let mut wt = hlx_wasmtex_config_default();
        match field {
            "tex_dir" => wt.tex_dir = invalid_ptr,
            "url" => wt.url = invalid_ptr,
            "cache_dir" => wt.cache_dir = invalid_ptr,
            _ => unreachable!(),
        }
        // SAFETY: `wt` and `&mut engine` are valid; `invalid_ptr` is null-terminated invalid UTF-8.
        let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
        assert_eq!(
            status,
            HlxStatus::HLX_ERR_INVALID_UTF8,
            "expected HLX_ERR_INVALID_UTF8 for {field}"
        );
        assert!(engine.is_null());
        assert!(last_error_string().contains(field));
    }
}

#[test]
fn wasmtex_new_rejects_empty_strings() {
    let empty = CString::new("").unwrap();
    let mut engine: *mut HlxEngine = ptr::null_mut();

    let mut wt = hlx_wasmtex_config_default();
    wt.tex_dir = empty.as_ptr();
    // SAFETY: All pointers are valid null-terminated C strings or valid output storage.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    assert_eq!(status, HlxStatus::HLX_ERR_INVALID_ARG);
    assert!(engine.is_null());
    assert!(last_error_string().contains("tex_dir"));

    let mut wt = hlx_wasmtex_config_default();
    wt.url = empty.as_ptr();
    // SAFETY: All pointers are valid null-terminated C strings or valid output storage.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    assert_eq!(status, HlxStatus::HLX_ERR_INVALID_ARG);
    assert!(engine.is_null());
    assert!(last_error_string().contains("url"));

    let mut wt = hlx_wasmtex_config_default();
    wt.cache_dir = empty.as_ptr();
    // SAFETY: All pointers are valid null-terminated C strings or valid output storage.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    assert_eq!(status, HlxStatus::HLX_ERR_INVALID_ARG);
    assert!(engine.is_null());
    assert!(last_error_string().contains("cache_dir"));
}

#[test]
fn wasmtex_new_missing_folder_returns_vfs_error() {
    let missing = temp_path("does_not_exist");
    let _ = std::fs::remove_dir_all(&missing);
    let c_dir = CString::new(missing.to_string_lossy().as_bytes()).unwrap();
    let wt = HlxWasmTexConfig {
        tex_dir: c_dir.as_ptr(),
        ..hlx_wasmtex_config_default()
    };

    let mut engine: *mut HlxEngine = ptr::null_mut();
    // SAFETY: `wt` and `&mut engine` are valid and properly aligned.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    assert_eq!(status, HlxStatus::HLX_ERR_VFS);
    assert!(engine.is_null());
    let msg = last_error_string();
    assert!(
        msg.contains("does not exist"),
        "expected missing-dir error message, got: {msg}"
    );
}

#[test]
fn wasmtex_new_file_instead_of_folder_returns_invalid_arg() {
    let file_path = temp_path("not_a_dir");
    std::fs::write(&file_path, b"not a directory").unwrap();
    let c_dir = CString::new(file_path.to_string_lossy().as_bytes()).unwrap();
    let wt = HlxWasmTexConfig {
        tex_dir: c_dir.as_ptr(),
        ..hlx_wasmtex_config_default()
    };

    let mut engine: *mut HlxEngine = ptr::null_mut();
    // SAFETY: `wt` and `&mut engine` are valid and properly aligned.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    let _ = std::fs::remove_file(&file_path);

    assert_eq!(status, HlxStatus::HLX_ERR_INVALID_ARG);
    assert!(engine.is_null());
    let msg = last_error_string();
    assert!(
        msg.contains("not a directory"),
        "expected not-a-directory error message, got: {msg}"
    );
}

#[test]
fn wasmtex_new_empty_folder_reports_missing_bundle_file() {
    let empty_dir = temp_path("empty_bundle");
    std::fs::create_dir_all(&empty_dir).unwrap();
    let c_dir = CString::new(empty_dir.to_string_lossy().as_bytes()).unwrap();
    let wt = HlxWasmTexConfig {
        tex_dir: c_dir.as_ptr(),
        use_module_cache: false,
        ..hlx_wasmtex_config_default()
    };

    let mut engine: *mut HlxEngine = ptr::null_mut();
    // SAFETY: `wt` and `&mut engine` are valid and properly aligned.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    let _ = std::fs::remove_dir_all(&empty_dir);

    assert_eq!(status, HlxStatus::HLX_ERR_COMPILE);
    assert!(engine.is_null());
    let msg = last_error_string();
    assert!(
        msg.contains("missing") || msg.contains("index.json"),
        "expected missing bundle file message, got: {msg}"
    );
}

#[test]
fn wasmtex_new_download_path_queries_configured_url_and_reports_missing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/tex", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut req_buf = [0u8; 4096];
        let n = stream.read(&mut req_buf).unwrap();
        let req = String::from_utf8_lossy(&req_buf[..n]).into_owned();
        let resp = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        req
    });

    let cache_dir = temp_path("dl_cache");
    let c_url = CString::new(url).unwrap();
    let c_cache = CString::new(cache_dir.to_string_lossy().as_bytes()).unwrap();
    let wt = HlxWasmTexConfig {
        tex_dir: ptr::null(),
        url: c_url.as_ptr(),
        cache_dir: c_cache.as_ptr(),
        has_date: true,
        date: ENGINE_DATE,
        use_module_cache: false,
    };

    let mut engine: *mut HlxEngine = ptr::null_mut();
    // SAFETY: `wt` and `&mut engine` are valid and properly aligned.
    let status = unsafe { hlx_engine_new_wasmtex(ptr::null(), &wt, &mut engine) };
    let req = server.join().unwrap();
    let _ = std::fs::remove_dir_all(&cache_dir);

    assert!(
        req.starts_with("GET /tex/"),
        "expected request to configured URL path, got: {req}"
    );
    assert_eq!(status, HlxStatus::HLX_ERR_COMPILE);
    assert!(engine.is_null());
    // SAFETY: Passing NULL to `hlx_engine_free` is a documented no-op.
    unsafe { hlx_engine_free(engine) };
}
