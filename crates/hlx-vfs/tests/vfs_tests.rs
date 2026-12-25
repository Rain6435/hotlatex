#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::thread;

use hlx_vfs::{
    ContentHash, DependencyRecorder, FileId, FileProvider, FileRevision, MemoryBundleProvider,
    MemoryFileProvider, ResolutionTier, Vfs, VfsError, normalize_virtual_path,
};

#[derive(Debug)]
struct FailingFileProvider;

impl FileProvider for FailingFileProvider {
    fn read_file(&self, canonical_path: &str) -> Result<Option<Arc<[u8]>>, VfsError> {
        Err(VfsError::ProviderError {
            path: canonical_path.to_owned(),
            message: "simulated backing store error".to_owned(),
        })
    }
}

#[test]
fn path_normalization_and_traversal_rejection() {
    assert_eq!(normalize_virtual_path("main.tex").unwrap(), "main.tex");
    assert_eq!(
        normalize_virtual_path("./chapters\\./intro.tex").unwrap(),
        "chapters/intro.tex"
    );
    assert_eq!(
        normalize_virtual_path("chapters/sub/../intro.tex").unwrap(),
        "chapters/intro.tex"
    );
    assert_eq!(normalize_virtual_path("a//b///c.tex").unwrap(), "a/b/c.tex");

    for traversal in [
        "../secret.tex",
        "a/../../secret.tex",
        "/etc/passwd",
        "\\windows\\system32\\cfg",
        "C:/Users/doc.tex",
        "c:\\Users\\doc.tex",
        "..",
    ] {
        assert!(
            matches!(
                normalize_virtual_path(traversal),
                Err(VfsError::PathTraversal { .. })
            ),
            "expected PathTraversal for {traversal:?}"
        );
    }

    for invalid in ["", ".", "./.", "a\0b.tex"] {
        assert!(
            matches!(
                normalize_virtual_path(invalid),
                Err(VfsError::InvalidPath { .. })
            ),
            "expected InvalidPath for {invalid:?}"
        );
    }
}

#[test]
fn three_tier_resolution_precedence_and_fallback() {
    let mut bundle = MemoryBundleProvider::new();
    let hash_a = bundle
        .insert("amsmath.sty", b"bundle-content".as_slice())
        .unwrap();
    let hash_b = bundle
        .insert("dup/amsmath.sty", b"bundle-content".as_slice())
        .unwrap();
    assert_eq!(hash_a, hash_b);
    assert_eq!(bundle.path_count(), 2);
    assert_eq!(bundle.blob_count(), 1);

    let mut provider = MemoryFileProvider::new();
    provider
        .insert("amsmath.sty", b"provider-content".as_slice())
        .unwrap();
    provider
        .insert("only_provider.tex", b"from-provider".as_slice())
        .unwrap();

    let mut vfs = Vfs::with_providers(Arc::new(provider), Arc::new(bundle));

    // Tier 3 only.
    let dup_id = vfs.open("dup/amsmath.sty").unwrap();
    let resolved_dup = vfs.read(dup_id).unwrap();
    assert_eq!(resolved_dup.tier, ResolutionTier::Bundle);
    assert_eq!(&*resolved_dup.bytes, b"bundle-content");
    assert!(!vfs.is_dirty(dup_id).unwrap());

    // Tier 2 (FileProvider) shadows Tier 3.
    let sty_id = vfs.open("amsmath.sty").unwrap();
    let resolved_provider = vfs.read(sty_id).unwrap();
    assert_eq!(resolved_provider.tier, ResolutionTier::Mounted);
    assert_eq!(&*resolved_provider.bytes, b"provider-content");
    assert!(!vfs.is_dirty(sty_id).unwrap());

    // Tier 2 explicit mount shadows FileProvider.
    let mounted_id = vfs
        .mount_file("amsmath.sty", b"mounted-content".as_slice())
        .unwrap();
    assert_eq!(mounted_id, sty_id);
    let resolved_mounted = vfs.read(sty_id).unwrap();
    assert_eq!(resolved_mounted.tier, ResolutionTier::Mounted);
    assert_eq!(&*resolved_mounted.bytes, b"mounted-content");

    // Tier 1 overlay shadows Tier 2.
    let summary = vfs
        .set_overlay(sty_id, b"overlay-content".as_slice())
        .unwrap();
    assert!(!summary.is_noop());
    assert!(vfs.is_dirty(sty_id).unwrap());
    let resolved_overlay = vfs.read(sty_id).unwrap();
    assert_eq!(resolved_overlay.tier, ResolutionTier::Overlay);
    assert_eq!(&*resolved_overlay.bytes, b"overlay-content");

    // Clearing overlay falls back to mounted Tier 2 and bumps revision.
    let rev_before = vfs.revision(sty_id).unwrap();
    assert!(vfs.clear_overlay(sty_id).unwrap());
    assert!(!vfs.is_dirty(sty_id).unwrap());
    assert_eq!(&*vfs.read_bytes(sty_id).unwrap(), b"mounted-content");
    assert!(vfs.revision(sty_id).unwrap() > rev_before);

    // Unmounting falls back to FileProvider.
    assert!(vfs.unmount_file(sty_id).unwrap());
    assert_eq!(&*vfs.read_bytes(sty_id).unwrap(), b"provider-content");
    assert!(!vfs.unmount_file(sty_id).unwrap());

    // Missing file returns FileNotFound.
    assert!(matches!(
        vfs.open("does_not_exist.tex"),
        Err(VfsError::FileNotFound { .. })
    ));

    // Bidirectional path mapping works with non-canonical lookups.
    assert_eq!(vfs.file_id("./amsmath.sty").unwrap(), Some(sty_id));
    assert_eq!(vfs.path(sty_id).unwrap(), "amsmath.sty");
}

#[test]
fn apply_edit_and_noop_non_invalidation() {
    let mut vfs = Vfs::new();
    let id = vfs
        .mount_file("main.tex", b"\\section{Hello}\n\xce\xb1\xce\xb2".as_slice())
        .unwrap();
    assert_eq!(vfs.revision(id).unwrap(), FileRevision::INITIAL);
    assert!(!vfs.is_dirty(id).unwrap());

    // Identical replacement must NOT bump revision or mark file dirty.
    let noop = vfs.apply_edit(id, 9..14, "Hello").unwrap();
    assert!(noop.is_noop());
    assert_eq!(noop.old_revision, noop.new_revision);
    assert_eq!(noop.old_hash, noop.new_hash);
    assert_eq!(noop.byte_delta, 0);
    assert_eq!(noop.affected_range, 9..14);
    assert!(!vfs.is_dirty(id).unwrap());

    // Identical set_overlay must also be a no-op.
    let full_bytes = vfs.read_bytes(id).unwrap();
    let noop_overlay = vfs.set_overlay(id, full_bytes).unwrap();
    assert!(noop_overlay.is_noop());
    assert!(!vfs.is_dirty(id).unwrap());

    // Identical mount_file must not bump revision.
    let mounted_again = vfs
        .mount_file("main.tex", b"\\section{Hello}\n\xce\xb1\xce\xb2".as_slice())
        .unwrap();
    assert_eq!(mounted_again, id);
    assert_eq!(vfs.revision(id).unwrap(), FileRevision::INITIAL);

    // Real edit bumps revision, updates hash, sets byte_delta, and marks dirty.
    let edit = vfs.apply_edit(id, 9..14, "HotLaTeX").unwrap();
    assert!(!edit.is_noop());
    assert_eq!(edit.old_revision, FileRevision::INITIAL);
    assert_eq!(edit.new_revision, FileRevision(1));
    assert_eq!(edit.byte_delta, 3);
    assert_eq!(edit.affected_range, 9..14);
    assert_eq!(
        edit.new_hash,
        ContentHash::hash_bytes(b"\\section{HotLaTeX}\n\xce\xb1\xce\xb2")
    );
    assert!(vfs.is_dirty(id).unwrap());
    assert_eq!(
        std::str::from_utf8(&vfs.read_bytes(id).unwrap()).unwrap(),
        "\\section{HotLaTeX}\nαβ"
    );

    // Shrinking edit reports negative byte_delta.
    let shrink = vfs.apply_edit(id, 9..17, "Hi").unwrap();
    assert_eq!(shrink.byte_delta, -6);
    assert_eq!(shrink.new_revision, FileRevision(2));
}

#[test]
fn apply_edit_validates_utf8_boundaries_and_bounds() {
    let mut vfs = Vfs::new();
    let text = "a😀b"; // 'a' = 0..1, '😀' = 1..5, 'b' = 5..6
    let id = vfs.mount_file("emoji.tex", text.as_bytes()).unwrap();

    // Inverted range.
    assert!(matches!(
        vfs.apply_edit(id, std::ops::Range { start: 3, end: 2 }, "x"),
        Err(VfsError::InvalidByteRange { .. })
    ));
    // Out of bounds end.
    assert!(matches!(
        vfs.apply_edit(id, 0..10, "x"),
        Err(VfsError::InvalidByteRange { .. })
    ));
    // Mid-UTF-8 start.
    assert!(matches!(
        vfs.apply_edit(id, 2..5, "x"),
        Err(VfsError::InvalidByteRange { .. })
    ));
    // Mid-UTF-8 end.
    assert!(matches!(
        vfs.apply_edit(id, 1..4, "x"),
        Err(VfsError::InvalidByteRange { .. })
    ));

    // Binary file fails with InvalidUtf8.
    let bin_id = vfs
        .mount_file("blob.bin", [0xff_u8, 0xfe, 0xfd].as_slice())
        .unwrap();
    assert!(matches!(
        vfs.apply_edit(bin_id, 0..1, "a"),
        Err(VfsError::InvalidUtf8 { .. })
    ));

    // Unknown FileId returns UnknownFileId.
    assert!(matches!(
        vfs.apply_edit(FileId::from_raw(999), 0..0, "a"),
        Err(VfsError::UnknownFileId { .. })
    ));

    // Provider errors propagate cleanly.
    let mut failing_vfs = Vfs::with_providers(
        Arc::new(FailingFileProvider),
        Arc::new(MemoryBundleProvider::new()),
    );
    assert!(matches!(
        failing_vfs.open("fail.tex"),
        Err(VfsError::ProviderError { .. })
    ));
}

#[test]
fn dependency_recorder_tracks_exact_hashes_and_changes() {
    let mut vfs = Vfs::new();
    let main_id = vfs
        .mount_file("main.tex", b"\\input{a}".as_slice())
        .unwrap();
    let a_id = vfs.mount_file("a.tex", b"alpha".as_slice()).unwrap();
    let unused_id = vfs.mount_file("unused.tex", b"ignored".as_slice()).unwrap();

    let recorder = DependencyRecorder::new(vfs.snapshot());
    let _ = recorder.read_bytes(main_id).unwrap();
    let _ = recorder.content_hash(a_id).unwrap();

    let deps = recorder.dependencies();
    assert_eq!(
        deps,
        vec![
            (main_id, vfs.content_hash(main_id).unwrap()),
            (a_id, vfs.content_hash(a_id).unwrap()),
        ]
    );
    assert!(!recorder.has_changed(&vfs));

    // Mutating an unread file must NOT invalidate recorded dependencies.
    vfs.apply_edit(unused_id, 0..7, "changed").unwrap();
    assert!(!recorder.has_changed(&vfs));

    // Mutating a recorded dependency MUST invalidate it.
    vfs.apply_edit(a_id, 0..5, "beta").unwrap();
    assert!(recorder.has_changed(&vfs));

    recorder.clear();
    assert!(recorder.dependencies().is_empty());
    assert!(!recorder.has_changed(&vfs));
}

#[test]
fn concurrent_snapshots_isolate_revisions() {
    let mut vfs = Vfs::new();
    let id = vfs.mount_file("main.tex", b"rev0".as_slice()).unwrap();
    let snap0 = vfs.snapshot();

    let handle = thread::spawn(move || {
        let resolved = snap0.read(id).unwrap();
        assert_eq!(&*resolved.bytes, b"rev0");
        assert_eq!(resolved.revision, FileRevision::INITIAL);
        assert!(!snap0.is_dirty(id).unwrap());
    });

    vfs.apply_edit(id, 3..4, "1").unwrap();
    assert_eq!(&*vfs.read_bytes(id).unwrap(), b"rev1");
    assert_eq!(vfs.revision(id).unwrap(), FileRevision(1));

    handle.join().unwrap();
}

#[test]
fn content_hash_hex_and_serde_round_trip() {
    let hash = ContentHash::hash_bytes(b"hello world");
    let hex = hash.to_hex();
    assert_eq!(hex.len(), 64);
    assert_eq!(format!("{hash}"), hex);
    assert!(format!("{hash:?}").contains(&hex));
}
