//! Access to the TeX installation of the web page.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use hlx_vfs::{BundleEntry, BundleProvider, ContentHash, VfsError};
use js_sys::{Function, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};

thread_local! {
    /// The function lives here because JS values cannot be part of a [`BundleProvider`], which has
    /// to be `Send`.
    static READ: RefCell<Option<Function>> = const { RefCell::new(None) };
}

/// Reads files with a JS function `(path) => Uint8Array | null` and remembers them.
#[derive(Debug, Default)]
pub(crate) struct TexFiles {
    known: Mutex<BTreeMap<String, Option<BundleEntry>>>,
}

impl TexFiles {
    pub(crate) fn new(read: Function) -> Self {
        READ.set(Some(read));
        Self::default()
    }
}

impl BundleProvider for TexFiles {
    fn resolve_hash(&self, canonical_path: &str) -> Option<ContentHash> {
        Some(self.read_file(canonical_path).ok()??.0)
    }

    fn read_by_hash(&self, hash: ContentHash) -> Result<Option<Arc<[u8]>>, VfsError> {
        let known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(known
            .values()
            .flatten()
            .find(|(known_hash, _)| *known_hash == hash)
            .map(|(_, bytes)| Arc::clone(bytes)))
    }

    fn read_file(&self, canonical_path: &str) -> Result<Option<BundleEntry>, VfsError> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = known.get(canonical_path) {
            return Ok(entry.clone());
        }
        let Some(read) = READ.with_borrow(Clone::clone) else {
            return Ok(None);
        };
        // A failed download may work the next time, so it is not remembered.
        let Ok(value) = read.call1(&JsValue::NULL, &JsValue::from_str(canonical_path)) else {
            return Ok(None);
        };
        let entry = value.dyn_into::<Uint8Array>().ok().map(|bytes| {
            let bytes: Arc<[u8]> = Arc::from(bytes.to_vec());
            (ContentHash::hash_bytes(&bytes), bytes)
        });
        // Documents can write figures themselves, and change them.
        let extension = canonical_path.rsplit('.').next().unwrap_or_default();
        let is_figure = matches!(extension, "eps" | "ps" | "pdf" | "png" | "jpg" | "jpeg");
        if canonical_path.starts_with("texmf/") || !is_figure {
            known.insert(canonical_path.to_owned(), entry.clone());
        }
        Ok(entry)
    }
}
