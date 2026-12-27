#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hlx_backend::{BackendError, CancelToken, CompilerBackend};
use hlx_backend_tex::{
    AssetTier, CheckpointedTexBackend, HandshakeMode, LsRDatabase, PicBoundsCache,
    TexAssetResolver, TexBridgeConfig, WorkerLauncher, XdvBuilder, XdvTranslator, probe_jpeg,
    probe_media, probe_pdf_page_bounds, probe_png,
};
use hlx_scene::{ImageFormat, PageScene, ResourceRegistry, SceneKind};
use hlx_vfs::{MemoryBundleProvider, Vfs};
use pdf_writer::{Pdf, Rect as PdfRect, Ref};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("hlx_t20_{prefix}_{}_{}", std::process::id(), id));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, body).expect("write script");
    let mut perms = fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod");
    path
}

#[cfg(unix)]
fn wait_until_pid_reaped(pid: u32) {
    use hlx_backend_tex::unix_ipc::{is_process_alive, is_zombie_process};
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !is_process_alive(pid) && !is_zombie_process(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !is_process_alive(pid),
        "process {pid} should not still be alive"
    );
    assert!(
        !is_zombie_process(pid),
        "process {pid} should not remain a zombie"
    );
}

fn page_text(page: &PageScene) -> String {
    page.items
        .iter()
        .filter_map(|item| match &item.kind {
            SceneKind::GlyphRun(run) => Some(run.unicode_text()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn make_png(width: u32, height: u32, dpi: Option<(u32, u32)>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    // IHDR
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);

    // Optional pHYs (unit = 1 => meters)
    if let Some((dpi_x, dpi_y)) = dpi {
        let ppu_x = ((f64::from(dpi_x)) / 0.0254).round() as u32;
        let ppu_y = ((f64::from(dpi_y)) / 0.0254).round() as u32;
        let mut phys = Vec::with_capacity(9);
        phys.extend_from_slice(&ppu_x.to_be_bytes());
        phys.extend_from_slice(&ppu_y.to_be_bytes());
        phys.push(1);
        push_png_chunk(&mut out, b"pHYs", &phys);
    }

    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    out.extend_from_slice(&0u32.to_be_bytes());
}

fn make_jpeg_jfif(width: u16, height: u16, dpi_x: u16, dpi_y: u16, sof_marker: u8) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    // APP0 JFIF (units = 1 => DPI)
    let mut app0 = Vec::new();
    app0.extend_from_slice(b"JFIF\0");
    app0.extend_from_slice(&[1, 1]); // version 1.1
    app0.push(1); // units = DPI
    app0.extend_from_slice(&dpi_x.to_be_bytes());
    app0.extend_from_slice(&dpi_y.to_be_bytes());
    app0.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&[0xFF, 0xE0]);
    out.extend_from_slice(&((app0.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app0);

    // SOF
    let sof = [
        8,
        (height >> 8) as u8,
        (height & 0xFF) as u8,
        (width >> 8) as u8,
        (width & 0xFF) as u8,
        3,
        1,
        0x11,
        0,
        2,
        0x11,
        0,
        3,
        0x11,
        0,
    ];
    out.extend_from_slice(&[0xFF, sof_marker]);
    out.extend_from_slice(&((sof.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&sof);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn make_jpeg_exif_dpi(width: u16, height: u16, dpi_x: u32, dpi_y: u32) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];

    // Little-endian TIFF inside APP1 Exif\0\0
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II");
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset = 8
    tiff.extend_from_slice(&3u16.to_le_bytes()); // 3 entries

    let val_base = 8u32 + 2 + 3 * 12 + 4;
    // Tag 0x011A XResolution (RATIONAL = 5, count = 1)
    tiff.extend_from_slice(&0x011Au16.to_le_bytes());
    tiff.extend_from_slice(&5u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&val_base.to_le_bytes());
    // Tag 0x011B YResolution (RATIONAL = 5, count = 1)
    tiff.extend_from_slice(&0x011Bu16.to_le_bytes());
    tiff.extend_from_slice(&5u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&(val_base + 8).to_le_bytes());
    // Tag 0x0128 ResolutionUnit (SHORT = 3, count = 1, inline value 2 = inch)
    tiff.extend_from_slice(&0x0128u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&2u32.to_le_bytes());
    // Next IFD offset
    tiff.extend_from_slice(&0u32.to_le_bytes());
    // RATIONAL payloads
    tiff.extend_from_slice(&dpi_x.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&dpi_y.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());

    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app1);

    let sof = [
        8,
        (height >> 8) as u8,
        (height & 0xFF) as u8,
        (width >> 8) as u8,
        (width & 0xFF) as u8,
        1,
        1,
        0x11,
        0,
    ];
    out.extend_from_slice(&[0xFF, 0xC2]); // SOF2 progressive
    out.extend_from_slice(&((sof.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&sof);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn make_multipage_pdf(
    page1_media: [f32; 4],
    page1_crop: Option<[f32; 4]>,
    page2_media: [f32; 4],
) -> Vec<u8> {
    let mut pdf = Pdf::new();
    let catalog_id = Ref::new(1);
    let pages_id = Ref::new(2);
    let page1_id = Ref::new(3);
    let page2_id = Ref::new(4);

    pdf.catalog(catalog_id).pages(pages_id);
    pdf.pages(pages_id).kids([page1_id, page2_id]).count(2);

    {
        let mut p1 = pdf.page(page1_id);
        p1.parent(pages_id);
        p1.media_box(PdfRect::new(
            page1_media[0],
            page1_media[1],
            page1_media[2],
            page1_media[3],
        ));
        if let Some(crop) = page1_crop {
            p1.crop_box(PdfRect::new(crop[0], crop[1], crop[2], crop[3]));
        }
    }
    {
        let mut p2 = pdf.page(page2_id);
        p2.parent(pages_id);
        p2.media_box(PdfRect::new(
            page2_media[0],
            page2_media[1],
            page2_media[2],
            page2_media[3],
        ));
    }

    pdf.finish()
}

#[test]
fn ls_r_parser_and_three_tier_open_precedence() {
    let dir = TempDir::new("lsr");
    let texmf = dir.path().join("texmf-dist");
    let ams_dir = texmf.join("tex/latex/amsmath");
    let geo_dir = texmf.join("tex/latex/geometry");
    fs::create_dir_all(&ams_dir).unwrap();
    fs::create_dir_all(&geo_dir).unwrap();

    fs::write(ams_dir.join("amsmath.sty"), b"% system amsmath\n").unwrap();
    fs::write(geo_dir.join("geometry.sty"), b"% system geometry\n").unwrap();
    fs::write(ams_dir.join("overlaid.sty"), b"% system overlaid\n").unwrap();

    let ls_r_contents = "\
% ls-R -- filename database for kpathsea; do not change this line.
./:
ls-R

./tex/latex/amsmath:
amsmath.sty
overlaid.sty
ghost.sty

./tex/latex/geometry:
geometry.sty
";
    let ls_r_path = texmf.join("ls-R");
    fs::write(&ls_r_path, ls_r_contents).unwrap();

    // Direct LsRDatabase tests.
    let db = LsRDatabase::from_file(&ls_r_path, &texmf).expect("parse ls-R");
    assert_eq!(db.entry_count(), 5);
    assert_eq!(db.resolve("amsmath.sty"), Some(ams_dir.join("amsmath.sty")));
    assert_eq!(
        db.resolve("./tex/latex/geometry/geometry.sty"),
        Some(geo_dir.join("geometry.sty"))
    );
    assert_eq!(
        db.resolve("ghost.sty"),
        None,
        "missing disk file must be skipped"
    );

    // 3-tier TexAssetResolver tests.
    let mut bundle = MemoryBundleProvider::new();
    bundle
        .insert("amsmath.sty", b"% bundle amsmath\n".to_vec())
        .unwrap();
    bundle
        .insert("overlaid.sty", b"% bundle overlaid\n".to_vec())
        .unwrap();
    bundle
        .insert("bundleonly.sty", b"% bundle only\n".to_vec())
        .unwrap();

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", b"\\documentclass{article}\n".to_vec())
        .unwrap();
    let overlaid_fid = vfs
        .mount_file("overlaid.sty", b"% mounted overlaid\n".to_vec())
        .unwrap();
    vfs.set_overlay(overlaid_fid, b"% dirty overlay overlaid\n".to_vec())
        .unwrap();

    let mut cfg = TexBridgeConfig {
        bundle_provider: Some(Arc::new(bundle)),
        allow_system_tex_search: true,
        ls_r_paths: vec![ls_r_path],
        ..Default::default()
    };
    let mut resolver = TexAssetResolver::from_config(&cfg);

    // Tier 1 (hlx-vfs dirty overlay) beats Bundle & ls-R.
    let r1 = resolver
        .resolve_read("overlaid.sty", Some(root), &vfs)
        .expect("resolve overlaid");
    assert_eq!(&*r1.bytes, b"% dirty overlay overlaid\n");
    assert!(matches!(r1.tier, AssetTier::Vfs { .. }));

    // Clear dirty overlay -> Tier 1 mounted file still beats Bundle & ls-R.
    vfs.clear_overlay(overlaid_fid).unwrap();
    let r1b = resolver
        .resolve_read("overlaid.sty", Some(root), &vfs)
        .expect("resolve mounted");
    assert_eq!(&*r1b.bytes, b"% mounted overlaid\n");

    // Tier 2 (BundleProvider) beats ls-R.
    let r2 = resolver
        .resolve_read("amsmath.sty", Some(root), &vfs)
        .expect("resolve bundle");
    assert_eq!(&*r2.bytes, b"% bundle amsmath\n");
    assert!(matches!(r2.tier, AssetTier::Bundle { .. }));

    // Tier 3 (ls-R) resolves system-only package when allow_system_tex_search = true.
    let r3 = resolver
        .resolve_read("geometry.sty", Some(root), &vfs)
        .expect("resolve system ls-R");
    assert_eq!(&*r3.bytes, b"% system geometry\n");
    assert!(matches!(r3.tier, AssetTier::SystemTex { .. }));

    // Missing file returns None (-> PASS).
    assert!(
        resolver
            .resolve_read("does_not_exist.sty", Some(root), &vfs)
            .is_none()
    );

    // allow_system_tex_search = false blocks ls-R while still allowing VFS & Bundle.
    cfg.allow_system_tex_search = false;
    let mut restricted = TexAssetResolver::from_config(&cfg);
    assert!(
        restricted
            .resolve_read("geometry.sty", Some(root), &vfs)
            .is_none()
    );
    assert!(
        restricted
            .resolve_read("bundleonly.sty", Some(root), &vfs)
            .is_some()
    );
}

#[test]
fn spic_gpic_real_png_jpeg_and_multipage_pdf_probing_and_cache_invalidation() {
    // 1. Real PNG with 72 DPI vs 144 DPI pHYs.
    let png_72 = make_png(120, 80, None);
    let m_png_72 = probe_png(&png_72).expect("probe png 72");
    assert_eq!(m_png_72.format, ImageFormat::Png);
    assert_eq!(m_png_72.pixel_size, Some((120, 80)));
    assert_eq!(m_png_72.bounds, [0.0, 0.0, 120.0, 80.0]);

    let png_144 = make_png(200, 100, Some((144, 144)));
    let m_png_144 = probe_png(&png_144).expect("probe png 144");
    assert_eq!(m_png_144.pixel_size, Some((200, 100)));
    assert!(
        (m_png_144.bounds[2] - 100.0).abs() < 0.2,
        "got {:?}",
        m_png_144.bounds
    );
    assert!(
        (m_png_144.bounds[3] - 50.0).abs() < 0.2,
        "got {:?}",
        m_png_144.bounds
    );

    // 2. Real JPEG with JFIF 144 DPI (SOF0) and EXIF 72 DPI (SOF2 progressive).
    let jpg_jfif = make_jpeg_jfif(320, 160, 144, 144, 0xC0);
    let m_jpg = probe_jpeg(&jpg_jfif).expect("probe jfif jpeg");
    assert_eq!(m_jpg.format, ImageFormat::Jpeg);
    assert_eq!(m_jpg.pixel_size, Some((320, 160)));
    assert_eq!(m_jpg.bounds, [0.0, 0.0, 160.0, 80.0]);

    let jpg_exif = make_jpeg_exif_dpi(90, 45, 72, 72);
    let m_exif = probe_jpeg(&jpg_exif).expect("probe exif progressive jpeg");
    assert_eq!(m_exif.format, ImageFormat::Jpeg);
    assert_eq!(m_exif.bounds, [0.0, 0.0, 90.0, 45.0]);

    // 3. Multi-page PDF via hayro-syntax (/CropBox vs /MediaBox, page=k).
    let pdf_v1 = make_multipage_pdf(
        [0.0, 0.0, 200.0, 100.0],
        Some([10.0, 15.0, 190.0, 95.0]),
        [0.0, 0.0, 300.0, 420.0],
    );
    let p1_crop = probe_pdf_page_bounds(&pdf_v1, 1, 1).expect("pdf page 1 cropbox");
    assert_eq!(p1_crop.format, ImageFormat::PdfXObject);
    assert_eq!(p1_crop.bounds, [10.0, 15.0, 190.0, 95.0]);

    let p1_media = probe_pdf_page_bounds(&pdf_v1, 1, 2).expect("pdf page 1 mediabox");
    assert_eq!(p1_media.bounds, [0.0, 0.0, 200.0, 100.0]);

    let p2_media = probe_pdf_page_bounds(&pdf_v1, 2, 1).expect("pdf page 2");
    assert_eq!(p2_media.bounds, [0.0, 0.0, 300.0, 420.0]);

    assert!(
        probe_pdf_page_bounds(&pdf_v1, 3, 1).is_none(),
        "page 3 out of bounds"
    );
    assert!(probe_media(&pdf_v1, "fig.pdf", 1, 2).is_some());

    // 4. PicBoundsCache hit + ContentHash invalidation + XdvTranslator integration.
    let mut vfs = Vfs::new();
    let pdf_fid = vfs.mount_file("fig.pdf", pdf_v1.clone()).unwrap();
    let _png_fid = vfs.mount_file("photo.png", png_144).unwrap();
    let _jpg_fid = vfs.mount_file("scan.jpg", jpg_jfif).unwrap();

    let mut cache = PicBoundsCache::new();
    let h1 = vfs.content_hash(pdf_fid).unwrap();
    let b1 = cache
        .probe_or_get("fig.pdf", h1, 1, 2, &vfs.read_bytes(pdf_fid).unwrap())
        .expect("probe page 2");
    assert_eq!(b1, [0.0, 0.0, 300.0, 420.0]);
    assert_eq!(cache.misses(), 1);
    assert_eq!(cache.hits(), 0);

    // Repeat with same ContentHash -> cache hit!
    let b1_hit = cache
        .probe_or_get("fig.pdf", h1, 1, 2, &vfs.read_bytes(pdf_fid).unwrap())
        .expect("cache hit");
    assert_eq!(b1_hit, b1);
    assert_eq!(cache.hits(), 1);

    // Update fig.pdf in VFS -> ContentHash changes -> cache miss & updated dimensions!
    let pdf_v2 = make_multipage_pdf([0.0, 0.0, 200.0, 100.0], None, [0.0, 0.0, 500.0, 250.0]);
    vfs.set_overlay(pdf_fid, pdf_v2).unwrap();
    let h2 = vfs.content_hash(pdf_fid).unwrap();
    assert_ne!(h1, h2);
    let b2 = cache
        .probe_or_get("fig.pdf", h2, 1, 2, &vfs.read_bytes(pdf_fid).unwrap())
        .expect("probe updated page 2");
    assert_eq!(b2, [0.0, 0.0, 500.0, 250.0]);
    assert_eq!(cache.misses(), 2);

    // Verify XdvTranslator extracts real probed dimensions for PDF page 2, PNG, and JPEG.
    let mut xdv = XdvBuilder::new();
    xdv.preamble(7, "media probe test");
    xdv.bop(1);
    xdv.pic_file(1, [65536, 0, 0, 65536, 0, 0], 2, "fig.pdf");
    xdv.pic_file(0, [65536, 0, 0, 65536, 0, 0], 0, "photo.png");
    xdv.pic_file(0, [65536, 0, 0, 65536, 0, 0], 0, "scan.jpg");
    xdv.eop();
    xdv.post();

    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let pages = translator
        .push_bytes(&xdv.into_bytes(), &mut resources, Some(&vfs))
        .expect("translate xdv");
    assert_eq!(pages.len(), 1);

    let img_sizes: Vec<(ImageFormat, f64, f64)> = pages[0]
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            SceneKind::Image(im) => {
                let desc = resources.image(im.image_id)?;
                Some((
                    desc.format,
                    desc.intrinsic_size.width,
                    desc.intrinsic_size.height,
                ))
            }
            _ => None,
        })
        .collect();
    assert_eq!(img_sizes.len(), 3);
    assert_eq!(img_sizes[0], (ImageFormat::PdfXObject, 500.0, 250.0));
    assert_eq!(img_sizes[1].0, ImageFormat::Png);
    assert!((img_sizes[1].1 - 100.0).abs() < 0.2);
    assert!((img_sizes[1].2 - 50.0).abs() < 0.2);
    assert_eq!(img_sizes[2], (ImageFormat::Jpeg, 160.0, 80.0));
}

#[test]
fn worker_discovery_fallback_and_missing_error() {
    let dir = TempDir::new("discover");
    let env_dir = dir.path().join("env_bin");
    let path_dir = dir.path().join("path_bin");
    let exe_dir = dir.path().join("exe_bin");
    fs::create_dir_all(&env_dir).unwrap();
    fs::create_dir_all(&path_dir).unwrap();
    fs::create_dir_all(&exe_dir).unwrap();

    #[cfg(unix)]
    let (explicit_bin, env_bin, path_bin, sibling_bin) = (
        write_executable_script(dir.path(), "explicit-xetex", "#!/bin/sh\nexit 0\n"),
        write_executable_script(&env_dir, "custom-env-xetex", "#!/bin/sh\nexit 0\n"),
        write_executable_script(&path_dir, "texpresso-xetex", "#!/bin/sh\nexit 0\n"),
        write_executable_script(&exe_dir, "texpresso-xetex", "#!/bin/sh\nexit 0\n"),
    );
    #[cfg(not(unix))]
    let (explicit_bin, env_bin, path_bin, sibling_bin) = {
        let a = dir.path().join("explicit-xetex");
        let b = env_dir.join("custom-env-xetex");
        let c = path_dir.join("texpresso-xetex");
        let d = exe_dir.join("texpresso-xetex");
        fs::write(&a, b"").unwrap();
        fs::write(&b, b"").unwrap();
        fs::write(&c, b"").unwrap();
        fs::write(&d, b"").unwrap();
        (a, b, c, d)
    };

    let fake_exe = exe_dir.join("hlx");
    let path_joined = std::env::join_paths([&path_dir]).unwrap();

    // 1. Explicit worker_binary takes highest priority.
    let cfg_explicit = TexBridgeConfig::new(&explicit_bin);
    let found1 = WorkerLauncher::discover_binary_with_env(
        &cfg_explicit,
        Some(env_bin.as_os_str()),
        Some(path_joined.as_os_str()),
        Some(&fake_exe),
    )
    .expect("explicit bin");
    assert_eq!(found1, explicit_bin);

    // 2. worker_binary = None falls back to HLX_XETEX_BIN.
    let cfg_auto = TexBridgeConfig::default();
    let found2 = WorkerLauncher::discover_binary_with_env(
        &cfg_auto,
        Some(env_bin.as_os_str()),
        Some(path_joined.as_os_str()),
        Some(&fake_exe),
    )
    .expect("env bin");
    assert_eq!(found2, env_bin);

    // 3. Without HLX_XETEX_BIN, falls back to texpresso-xetex on PATH.
    let found3 = WorkerLauncher::discover_binary_with_env(
        &cfg_auto,
        None,
        Some(path_joined.as_os_str()),
        Some(&fake_exe),
    )
    .expect("PATH bin");
    assert_eq!(found3, path_bin);

    // 4. Without PATH hit, falls back to sibling next to current_exe.
    let empty_path = OsString::from("");
    let found4 = WorkerLauncher::discover_binary_with_env(
        &cfg_auto,
        None,
        Some(empty_path.as_os_str()),
        Some(&fake_exe),
    )
    .expect("sibling bin");
    assert_eq!(found4, sibling_bin);

    // 5. Missing everywhere returns actionable BackendError::WorkerNotFound { searched_paths }.
    let missing_cfg = TexBridgeConfig::new(dir.path().join("definitely-missing-xetex"));
    let err = WorkerLauncher::discover_binary_with_env(
        &missing_cfg,
        None,
        Some(empty_path.as_os_str()),
        Some(&fake_exe),
    )
    .unwrap_err()
    .into_backend_error();
    match err {
        BackendError::WorkerNotFound { searched_paths } => {
            assert!(!searched_paths.is_empty());
            let msg = BackendError::WorkerNotFound { searched_paths }.to_string();
            assert!(msg.contains("texpresso-xetex") && msg.contains("HLX_XETEX_BIN"));
        }
        other => panic!("expected WorkerNotFound, got {other:?}"),
    }

    // 6. Launch spec includes clean TeX args and env.
    let mut spec_cfg = TexBridgeConfig {
        handshake_mode: HandshakeMode::HlxTex,
        tex_inputs: vec![dir.path().join("inputs")],
        fmt_search_paths: vec![dir.path().join("fmts")],
        texmf_cnf: Some(dir.path().join("texmf.cnf")),
        ..Default::default()
    };
    let spec = WorkerLauncher::build_launch_spec(explicit_bin.clone(), &spec_cfg, "main.tex");
    assert!(spec.args.contains(&"-interaction=nonstopmode".to_owned()));
    assert!(spec.args.contains(&"-synctex=1".to_owned()));
    assert!(spec.env.iter().any(|(k, _)| k == "TEXINPUTS"));
    assert!(spec.env.iter().any(|(k, _)| k == "TEXFORMATS"));
    assert!(spec.env.iter().any(|(k, _)| k == "TEXMFCNF"));

    // 7. TeXpresso workers reject TeX options and take the root document.
    spec_cfg.handshake_mode = HandshakeMode::TeXpresso;
    spec_cfg.worker_args = vec!["-texlive".to_owned()];
    let spec = WorkerLauncher::build_launch_spec(explicit_bin.clone(), &spec_cfg, "main.tex");
    assert_eq!(spec.args, ["-texlive", "-texpresso", "main.tex"]);
    let spec = WorkerLauncher::build_launch_spec(explicit_bin, &spec_cfg, "-odd.tex");
    assert_eq!(spec.args.last().map(String::as_str), Some("./-odd.tex"));
}

#[cfg(unix)]
#[test]
fn handshake_timeout_and_crash_cleanup_zero_zombies() {
    let dir = TempDir::new("handshake");

    // 1. Timeout test: dummy script writes its PID then sleeps without speaking protocol.
    let timeout_pidfile = dir.path().join("timeout.pid");
    let timeout_script = write_executable_script(
        dir.path(),
        "hang_worker.sh",
        &format!(
            "#!/bin/sh\necho $$ > {}\nexec sleep 10\n",
            timeout_pidfile.display()
        ),
    );

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file(
            "main.tex",
            b"\\documentclass{article}\\begin{document}hi\\end{document}\n".to_vec(),
        )
        .unwrap();

    let mut cfg = TexBridgeConfig::new(&timeout_script);
    cfg.handshake_timeout = Duration::from_millis(150);
    cfg.termination_grace_period = Duration::from_millis(200);
    let mut backend = CheckpointedTexBackend::new(cfg).unwrap();
    backend.open_root(root, &vfs).unwrap();

    let started = Instant::now();
    let res = backend.converge_background(&vfs, &CancelToken::new());
    let elapsed = started.elapsed();
    assert!(
        matches!(res, Err(BackendError::WorkerHandshakeFailed { .. })),
        "expected WorkerHandshakeFailed, got {res:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "handshake timeout took too long: {elapsed:?}"
    );

    if let Ok(pid_str) = fs::read_to_string(&timeout_pidfile)
        && let Ok(pid) = pid_str.trim().parse::<u32>()
    {
        wait_until_pid_reaped(pid);
    }

    // 2. Crash test: dummy binary exits immediately before completing handshake.
    let crash_pidfile = dir.path().join("crash.pid");
    let crash_script = write_executable_script(
        dir.path(),
        "crash_worker.sh",
        &format!("#!/bin/sh\necho $$ > {}\nexit 1\n", crash_pidfile.display()),
    );
    let mut crash_cfg = TexBridgeConfig::new(&crash_script);
    crash_cfg.handshake_timeout = Duration::from_secs(2);
    let mut crash_backend = CheckpointedTexBackend::new(crash_cfg).unwrap();
    crash_backend.open_root(root, &vfs).unwrap();
    let crash_res = crash_backend.converge_background(&vfs, &CancelToken::new());
    assert!(
        matches!(crash_res, Err(BackendError::WorkerHandshakeFailed { .. })),
        "expected WorkerHandshakeFailed on crash, got {crash_res:?}"
    );
    if let Ok(pid_str) = fs::read_to_string(&crash_pidfile)
        && let Ok(pid) = pid_str.trim().parse::<u32>()
    {
        wait_until_pid_reaped(pid);
    }
}

#[cfg(unix)]
fn write_python_protocol_worker(dir: &Path) -> Option<PathBuf> {
    if Command::new("python3").arg("--version").output().is_err() {
        return None;
    }
    let script = r#"#!/usr/bin/env python3
import os, struct, sys

fd = int(os.environ["HLX_TEX_IPC_FD"])

def read_exact(n):
    buf = bytearray()
    while len(buf) < n:
        chunk = os.read(fd, n - len(buf))
        if not chunk:
            raise EOFError("eof")
        buf.extend(chunk)
    return bytes(buf)

def write_all(b):
    mv = memoryview(b)
    while mv:
        w = os.write(fd, mv)
        mv = mv[w:]

def send_msg(tag, payload=b""):
    write_all(tag + payload)

def send_lp_str(s):
    b = s.encode("utf-8")
    return struct.pack("<I", len(b)) + b

def send_lp_bytes(b):
    return struct.pack("<I", len(b)) + b

def recv_srv():
    tag = read_exact(4)
    if tag in (b"DONE", b"PASS", b"FORK", b"FLSH"):
        return tag, None
    if tag == b"READ":
        (n,) = struct.unpack("<I", read_exact(4))
        return tag, read_exact(n)
    if tag == b"GPIC":
        return tag, struct.unpack("<4d", read_exact(32))
    raise RuntimeError(f"unknown server tag {tag!r}")

def open_file(fid, mode, path):
    send_msg(b"OPEN", struct.pack("<IB", fid, mode) + send_lp_str(path))
    tag, _ = recv_srv()
    return tag == b"DONE"

def read_all_file(fid):
    out = bytearray()
    while True:
        send_msg(b"READ", struct.pack("<II", fid, 4096))
        tag, data = recv_srv()
        if tag == b"FLSH":
            continue
        if tag == b"DONE":
            continue
        if tag != b"READ":
            raise RuntimeError(f"unexpected {tag}")
        if not data:
            break
        out.extend(data)
    send_msg(b"SEEN", struct.pack("<IQ", fid, len(out)))
    send_msg(b"CLOS", struct.pack("<I", fid))
    recv_srv()
    return bytes(out)

def write_file(fid, data):
    send_msg(b"WRIT", struct.pack("<I", fid) + send_lp_bytes(data))
    recv_srv()

def close_file(fid):
    send_msg(b"CLOS", struct.pack("<I", fid))
    recv_srv()

# Minimal XDV v7 encoder matching hlx-backend-tex::XdvBuilder
def xdv_pre():
    comment = b"py mock"
    return bytes([247, 7]) + struct.pack(">III", 25400000, 473628672, 1000) + bytes([len(comment)]) + comment

def xdv_font(fnum, name):
    nb = name.encode("utf-8")
    return bytes([252]) + struct.pack(">IiH", fnum, 12 * 65536, 0) + bytes([len(nb)]) + nb + struct.pack(">I", 0)

def xdv_text_page(page_num, text):
    out = bytearray()
    out.append(139) # bop
    for i in range(11):
        out.extend(struct.pack(">i", page_num if i == 0 else 0))
    out.extend(bytes([171 + 1])) # fnt_num_1
    utf16 = text.encode("utf-16-be")
    n = len(text)
    adv = 6 * 65536
    width = n * adv
    out.append(254)
    out.extend(struct.pack(">H", len(utf16) // 2))
    out.extend(utf16)
    out.extend(struct.pack(">iH", width, n))
    for i in range(n):
        out.extend(struct.pack(">ii", i * adv, 0))
    for ch in text:
        out.extend(struct.pack(">H", ord(ch) & 0xFFFF))
    out.append(140) # eop
    return bytes(out)

def xdv_post():
    return bytes([248])

# Handshake
srv_magic = read_exact(8)
assert srv_magic == b"HLXTEX01", srv_magic
write_all(b"HLXTEX01")

assert open_file(1, 0, "main.tex")
src = read_all_file(1).decode("utf-8")

open_file(2, 1, "main.xdv")
open_file(3, 1, "main.log")
write_file(2, xdv_pre() + xdv_font(1, "MockFont"))

mode = os.environ.get("HLX_PY_WORKER_MODE", "aux")
if mode == "open_tiers":
    parts = []
    for pkg in ["overlaid.sty", "bundled.sty", "sysonly.sty", "missing_pkg.sty"]:
        if open_file(10, 0, pkg):
            content = read_all_file(10).decode("utf-8").strip()
            parts.append(f"{pkg}={content}")
        else:
            parts.append(f"{pkg}=PASS")
    write_file(2, xdv_text_page(1, "|".join(parts)) + xdv_post())
elif mode == "aux":
    aux_text = ""
    if open_file(11, 0, "main.aux"):
        aux_text = read_all_file(11).decode("utf-8")
    label_val = "1" if "\\newlabel{sec:intro}{{1}{1}}" in aux_text else "??"
    rendered = f"See Section {label_val}"
    write_file(2, xdv_text_page(1, rendered) + xdv_post())
    open_file(12, 1, "main.aux")
    write_file(12, b"\\newlabel{sec:intro}{{1}{1}}\n")
    close_file(12)
elif mode == "divergent_aux":
    prev = 0
    if open_file(11, 0, "main.aux"):
        prev = int(read_all_file(11).decode("utf-8").strip() or "0")
    nxt = prev + 1
    write_file(2, xdv_text_page(1, f"Pass {nxt}") + xdv_post())
    open_file(12, 1, "main.aux")
    write_file(12, f"{nxt}\n".encode("utf-8"))
    close_file(12)

close_file(2)
close_file(3)
send_msg(b"DONE", struct.pack("<i", 0))
"#;
    Some(write_executable_script(dir, "py_worker.py", script))
}

#[cfg(unix)]
#[test]
fn three_tier_open_and_aux_two_pass_convergence_e2e() {
    let dir = TempDir::new("e2e");
    let Some(worker_path) = write_python_protocol_worker(dir.path()) else {
        eprintln!("skipping python3 e2e test because python3 is not available");
        return;
    };

    // 1. Test 3-tier OPEN resolution end-to-end through CheckpointedTexBackend.
    let texmf = dir.path().join("texmf-dist");
    let pkg_dir = texmf.join("tex/latex/custom");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::write(pkg_dir.join("overlaid.sty"), b"system\n").unwrap();
    fs::write(pkg_dir.join("bundled.sty"), b"system\n").unwrap();
    fs::write(pkg_dir.join("sysonly.sty"), b"system\n").unwrap();
    let ls_r = texmf.join("ls-R");
    fs::write(
        &ls_r,
        "./tex/latex/custom:\noverlaid.sty\nbundled.sty\nsysonly.sty\n",
    )
    .unwrap();

    let mut bundle = MemoryBundleProvider::new();
    bundle.insert("overlaid.sty", b"bundle\n".to_vec()).unwrap();
    bundle.insert("bundled.sty", b"bundle\n".to_vec()).unwrap();

    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file(
            "main.tex",
            b"\\documentclass{article}\n\\begin{document}\nHi\n\\end{document}\n".to_vec(),
        )
        .unwrap();
    let ov_fid = vfs
        .mount_file("overlaid.sty", b"mounted\n".to_vec())
        .unwrap();
    vfs.set_overlay(ov_fid, b"overlay\n".to_vec()).unwrap();

    let mut cfg = TexBridgeConfig::new(&worker_path);
    cfg.handshake_mode = HandshakeMode::HlxTex;
    cfg.non_interactive = false;
    cfg.synctex = false;
    cfg.worker_env = vec![("HLX_PY_WORKER_MODE".to_owned(), "open_tiers".to_owned())];
    cfg.bundle_provider = Some(Arc::new(bundle));
    cfg.allow_system_tex_search = true;
    cfg.ls_r_paths = vec![ls_r];

    let mut backend = CheckpointedTexBackend::new(cfg).unwrap();
    backend.open_root(root, &vfs).unwrap();
    let out = backend
        .converge_background(&vfs, &CancelToken::new())
        .expect("3-tier open compile");
    assert_eq!(out.pages.len(), 1);
    assert_eq!(
        page_text(&out.pages[0]),
        "overlaid.sty=overlay|bundled.sty=bundle|sysonly.sty=system|missing_pkg.sty=PASS"
    );

    // 2. Test 2-pass .aux convergence and viewport reuse.
    let mut cfg_aux = TexBridgeConfig::new(&worker_path);
    cfg_aux.handshake_mode = HandshakeMode::HlxTex;
    cfg_aux.non_interactive = false;
    cfg_aux.synctex = false;
    cfg_aux.worker_env = vec![("HLX_PY_WORKER_MODE".to_owned(), "aux".to_owned())];
    cfg_aux.allow_system_tex_search = false;

    let mut backend_aux = CheckpointedTexBackend::new(cfg_aux).unwrap();
    backend_aux.open_root(root, &vfs).unwrap();
    let out_aux = backend_aux
        .converge_background(&vfs, &CancelToken::new())
        .expect("aux convergence");
    assert!(out_aux.converged);
    assert_eq!(out_aux.metrics.passes, 2);
    assert_eq!(out_aux.pages.len(), 1);
    assert_eq!(page_text(&out_aux.pages[0]), "See Section 1");

    // Fast-path compile_viewport immediately after convergence reuses persisted .aux on pass 1!
    let vp_out = backend_aux
        .compile_viewport(&vfs, 0, &CancelToken::new())
        .expect("viewport compile with persisted aux");
    assert_eq!(vp_out.metrics.passes, 1);
    assert_eq!(page_text(&vp_out.pages[0]), "See Section 1");

    // 3. Test 5-pass convergence cap on perpetually changing .aux.
    let mut cfg_div = TexBridgeConfig::new(&worker_path);
    cfg_div.handshake_mode = HandshakeMode::HlxTex;
    cfg_div.non_interactive = false;
    cfg_div.synctex = false;
    cfg_div.worker_env = vec![("HLX_PY_WORKER_MODE".to_owned(), "divergent_aux".to_owned())];
    cfg_div.allow_system_tex_search = false;
    let mut backend_div = CheckpointedTexBackend::new(cfg_div).unwrap();
    backend_div.open_root(root, &vfs).unwrap();
    let out_div = backend_div
        .converge_background(&vfs, &CancelToken::new())
        .expect("capped convergence");
    assert_eq!(out_div.metrics.passes, 5);
    assert!(!out_div.converged);
    assert_eq!(page_text(&out_div.pages[0]), "Pass 5");
}

#[test]
fn log_lines_wrapped_by_tex_keep_their_line_number() {
    let mut vfs = Vfs::new();
    let root = vfs
        .mount_file("main.tex", "text\n".repeat(30).into_bytes())
        .unwrap();
    let message =
        "LaTeX Warning: Citation `knuth1981breaking' on page 1 undefined on input line 17.";
    let log = format!("(./main.tex\n{}\n{}\n)\n", &message[..79], &message[79..]);
    let mut spans = hlx_backend_tex::SourceSpanStore::new();
    let diagnostics = hlx_backend_tex::parse_tex_log(&log, Some(root), &vfs, &mut spans);
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].message.ends_with("on input line 17."));
    assert_eq!(diagnostics[0].location.map(|l| l.line), Some(16));
}

#[cfg(unix)]
#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn real_xetex_worker_amsmath_rollback_and_qpdf_check() {
    let Ok(bin) = std::env::var("HLX_XETEX_BIN") else {
        return;
    };
    let mut cfg = TexBridgeConfig::new(bin);
    cfg.allow_system_tex_search = true;

    let mut vfs = Vfs::new();
    let doc = "\
\\documentclass{article}
\\usepackage{amsmath}
\\begin{document}
\\section{Intro}\\label{sec:intro}
Hello $E = mc^2$, see Section~\\ref{sec:intro}.
\\newpage
Second page initial text.
\\end{document}
";
    let root = vfs.mount_file("main.tex", doc.as_bytes().to_vec()).unwrap();
    let mut backend = CheckpointedTexBackend::new(cfg).unwrap();
    backend.open_root(root, &vfs).unwrap();

    let cancel = CancelToken::new();
    let out1 = backend
        .converge_background(&vfs, &cancel)
        .expect("compile 1");
    assert!(out1.converged);
    assert!(out1.pages.len() >= 2);

    // Edit page 2 and verify incremental rollback.
    let needle = "Second page initial text.";
    let start = doc.find(needle).unwrap();
    let edit = vfs
        .apply_edit(
            root,
            start..start + needle.len(),
            "Second page EDITED text.",
        )
        .unwrap();
    backend.notify_edit(&edit, &vfs);

    let out2 = backend
        .converge_background(&vfs, &cancel)
        .expect("compile 2");
    assert!(out2.converged);
    assert!(backend.last_run_stats().resumed_from_snapshot.is_some());

    // Emit incremental PDF via hlx-pdf-inc and validate with qpdf --check.
    let mut session =
        hlx_pdf_inc::IncrementalPdfSession::new(hlx_pdf_inc::PdfVersion::Pdf20, [1u8; 16]);
    let fallback_font =
        hlx_backend::builtin_font_bytes(hlx_backend::FontSlot::SerifRegular).to_vec();
    for fid in out1.resources.font_ids() {
        if let Some(f) = out1.resources.font(fid) {
            session.provide_font_bytes(f.content_hash, fallback_font.clone());
        }
    }
    for fid in out2.resources.font_ids() {
        if let Some(f) = out2.resources.font(fid) {
            session.provide_font_bytes(f.content_hash, fallback_font.clone());
        }
    }
    let rev0 = session
        .initialize(&out1.document, &out1.resources)
        .expect("initialize rev0");
    let diff = hlx_scene::diff_documents(&out1.document, &out2.document);
    let _patch = session
        .apply_diff(&diff, &out2.document, &out2.resources)
        .expect("apply diff rev1");
    let pdf_bytes = session.full_bytes();
    assert!(!rev0.appended_bytes.is_empty() && !pdf_bytes.is_empty());

    let dir = TempDir::new("qpdf");
    let pdf_path = dir.path().join("out.pdf");
    fs::write(&pdf_path, pdf_bytes).unwrap();
    let qpdf = Command::new("qpdf")
        .args(["--check"])
        .arg(&pdf_path)
        .output()
        .expect("run qpdf --check");
    assert!(
        qpdf.status.success(),
        "qpdf --check failed: {}",
        String::from_utf8_lossy(&qpdf.stderr)
    );
}

#[cfg(unix)]
#[test]
#[ignore = "requires HLX_XETEX_BIN pointing to a checkpointable XeTeX/TeXpresso worker binary"]
fn real_xetex_worker_edits_and_errors() {
    let Ok(bin) = std::env::var("HLX_XETEX_BIN") else {
        return;
    };
    let body: String = (1..=30)
        .map(|n| format!("Body of page {n}.\n\\newpage\n"))
        .collect();
    let main = format!(
        "\\documentclass{{article}}\n\\begin{{document}}\n{body}\\input{{chapter}}\n\\end{{document}}\n"
    );
    let mut vfs = Vfs::new();
    let root = vfs.mount_file("main.tex", main.into_bytes()).unwrap();
    let chapter = vfs
        .mount_file("chapter.tex", b"Chapter text.\n".to_vec())
        .unwrap();
    let mut backend = CheckpointedTexBackend::new(TexBridgeConfig::new(bin)).unwrap();
    backend.open_root(root, &vfs).unwrap();
    let cancel = CancelToken::new();

    // Stopping at a page leaves checkpoints from which the rest can be compiled.
    let out = backend.compile_viewport(&vfs, 2, &cancel).unwrap();
    assert_eq!(out.pages.len(), 3);
    let out = backend.converge_background(&vfs, &cancel).unwrap();
    assert!(out.converged, "{:?}", out.diagnostics);
    assert_eq!(out.pages.len(), 31);

    // Going back to an early page discards later checkpoints instead of waiting for them.
    let out = backend.compile_viewport(&vfs, 2, &cancel).unwrap();
    assert_eq!(out.pages.len(), 3);
    let out = backend.converge_background(&vfs, &cancel).unwrap();
    assert_eq!(out.pages.len(), 31);

    // Text appended after the end of a file that was already read to its end.
    let last_page = out.pages[30].pdf_hash;
    let end = vfs.read_bytes(chapter).unwrap().len();
    let edit = vfs.apply_edit(chapter, end..end, "Appendix.\n").unwrap();
    backend.notify_edit(&edit, &vfs);
    let out = backend.converge_background(&vfs, &cancel).unwrap();
    assert_ne!(out.pages[30].pdf_hash, last_page);
    assert_eq!(backend.last_run_stats().pages_executed_this_run, [30]);

    // An error is reported where it is, and fixing it recovers.
    let source = String::from_utf8(vfs.read_bytes(root).unwrap().to_vec()).unwrap();
    let good = "Body of page 20.";
    let start = source.find(good).unwrap();
    let bad = "Body \\undefinedcmd{} 20.";
    let edit = vfs
        .apply_edit(root, start..start + good.len(), bad)
        .unwrap();
    backend.notify_edit(&edit, &vfs);
    let out = backend.converge_background(&vfs, &cancel).unwrap();
    let error = out
        .diagnostics
        .iter()
        .find(|d| d.severity == hlx_backend::Severity::Error)
        .expect("an error");
    assert_eq!(error.code, hlx_backend::DiagnosticCode::UnknownCommand);
    let line = source[..start].lines().count() as u32;
    assert_eq!(error.location.map(|l| l.line), Some(line));
    let edit = vfs
        .apply_edit(root, start..start + bad.len(), good)
        .unwrap();
    backend.notify_edit(&edit, &vfs);
    let out = backend.converge_background(&vfs, &cancel).unwrap();
    assert!(out.converged, "{:?}", out.diagnostics);
    assert_eq!(out.pages.len(), 31);

    let pids = backend.snapshot_pids();
    drop(backend);
    for pid in pids {
        wait_until_pid_reaped(pid);
    }
}
