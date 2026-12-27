use std::collections::{BTreeMap, BTreeSet};

use hlx_scene::{
    ContentHash, ImageFormat, ImageId, ImageResource, MAX_GROUP_DEPTH, PageScene, ResourceRegistry,
    SceneItem, SceneKind, Size,
};
use pdf_writer::Ref;

use crate::allocator::ObjIdAllocator;
use crate::error::PdfError;

/// Live-session registration record for a deduplicated image or Form XObject.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveImageEntry {
    /// Content hash identifying the raw image payload.
    pub content_hash: ContentHash,
    /// Stable PDF indirect object reference for the `/XObject` stream.
    pub xobject_ref: Ref,
    /// Optional soft-mask (`/SMask`) stream reference for images carrying an alpha channel.
    pub smask_ref: Option<Ref>,
    /// Source encoding format of the image payload.
    pub format: ImageFormat,
    /// Intrinsic dimensions in pixels or points.
    pub intrinsic_size: Size,
    /// `true` once the XObject stream has been emitted into an incremental PDF revision.
    pub emitted: bool,
}

/// Deduplicating live-session registry for PDF image and Form XObjects.
///
/// Assigns stable indirect object references once per unique [`ContentHash`] and tracks whether
/// each resource has been emitted so subsequent revisions reference `/Im<id> <ref> 0 R` without
/// re-embedding bytes.
#[derive(Debug, Clone, Default)]
pub struct LiveImageRegistry {
    entries_by_hash: BTreeMap<ContentHash, LiveImageEntry>,
    id_to_hash: BTreeMap<ImageId, ContentHash>,
    page_images: BTreeMap<Ref, BTreeSet<ImageId>>,
    image_ref_counts: BTreeMap<ImageId, usize>,
}

impl LiveImageRegistry {
    /// Creates an empty [`LiveImageRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the deterministic PDF `/Resources /XObject` entry name for `image_id` (e.g., `"Im0"`).
    #[must_use]
    pub fn pdf_resource_name(image_id: ImageId) -> String {
        format!("Im{}", image_id.as_u32())
    }

    /// Registers an image resource, deduplicating against existing entries with the same
    /// [`ContentHash`].
    ///
    /// Existing entries keep their stable `xobject_ref`, optional `smask_ref`, and `emitted` flag.
    pub fn register_image(
        &mut self,
        resource: &ImageResource,
        has_soft_mask: bool,
        alloc: &mut ObjIdAllocator,
    ) -> Result<&LiveImageEntry, PdfError> {
        resource.validate()?;
        let hash = resource.content_hash;

        if self.entries_by_hash.contains_key(&hash) {
            self.id_to_hash.insert(resource.id, hash);
            return self
                .entries_by_hash
                .get(&hash)
                .ok_or(PdfError::UnknownImageHash { content_hash: hash });
        }

        let needed = if has_soft_mask { 2 } else { 1 };
        if alloc.remaining() < needed {
            return Err(PdfError::ObjectIdExhausted);
        }

        let xobject_ref = alloc.alloc()?;
        let smask_ref = if has_soft_mask {
            Some(alloc.alloc()?)
        } else {
            None
        };

        self.id_to_hash.insert(resource.id, hash);
        self.entries_by_hash.insert(
            hash,
            LiveImageEntry {
                content_hash: hash,
                xobject_ref,
                smask_ref,
                format: resource.format,
                intrinsic_size: resource.intrinsic_size,
                emitted: false,
            },
        );
        self.entries_by_hash
            .get(&hash)
            .ok_or(PdfError::UnknownImageHash { content_hash: hash })
    }

    /// Drops the registration of `content_hash` and returns its `/XObject` reference, so that the
    /// next registration emits a new object.
    pub(crate) fn forget(&mut self, content_hash: ContentHash) -> Option<Ref> {
        self.id_to_hash.retain(|_, hash| *hash != content_hash);
        self.entries_by_hash
            .remove(&content_hash)
            .map(|entry| entry.xobject_ref)
    }

    /// Looks up `image_id` in `resources` and registers it via [`Self::register_image`].
    pub fn register_from_scene(
        &mut self,
        image_id: ImageId,
        resources: &ResourceRegistry,
        has_soft_mask: bool,
        alloc: &mut ObjIdAllocator,
    ) -> Result<&LiveImageEntry, PdfError> {
        let resource = resources
            .image(image_id)
            .ok_or(PdfError::UnknownImage { image_id })?;
        self.register_image(resource, has_soft_mask, alloc)
    }

    /// Looks up a registered image entry by [`ImageId`].
    #[must_use]
    pub fn get(&self, image_id: ImageId) -> Option<&LiveImageEntry> {
        let hash = self.id_to_hash.get(&image_id)?;
        self.entries_by_hash.get(hash)
    }

    /// Looks up a registered image entry by [`ContentHash`].
    #[must_use]
    pub fn get_by_hash(&self, content_hash: ContentHash) -> Option<&LiveImageEntry> {
        self.entries_by_hash.get(&content_hash)
    }

    /// Returns the allocated PDF `/XObject` reference for `image_id`, if registered.
    #[must_use]
    pub fn xobject_ref(&self, image_id: ImageId) -> Option<Ref> {
        self.get(image_id).map(|entry| entry.xobject_ref)
    }

    /// Returns all images not yet emitted, sorted deterministically by `xobject_ref`.
    #[must_use]
    pub fn pending_images(&self) -> Vec<&LiveImageEntry> {
        let mut pending: Vec<&LiveImageEntry> = self
            .entries_by_hash
            .values()
            .filter(|entry| !entry.emitted)
            .collect();
        pending.sort_by_key(|entry| entry.xobject_ref);
        pending
    }

    /// Marks the image identified by `content_hash` as emitted into the incremental PDF stream.
    pub fn mark_emitted(&mut self, content_hash: ContentHash) -> Result<(), PdfError> {
        let entry = self
            .entries_by_hash
            .get_mut(&content_hash)
            .ok_or(PdfError::UnknownImageHash { content_hash })?;
        entry.emitted = true;
        Ok(())
    }

    /// Marks the image identified by `image_id` as emitted into the incremental PDF stream.
    pub fn mark_image_emitted(&mut self, image_id: ImageId) -> Result<(), PdfError> {
        let hash = *self
            .id_to_hash
            .get(&image_id)
            .ok_or(PdfError::UnknownImage { image_id })?;
        self.mark_emitted(hash)
    }

    /// Marks all currently registered images as emitted.
    pub fn mark_all_emitted(&mut self) {
        for entry in self.entries_by_hash.values_mut() {
            entry.emitted = true;
        }
    }

    /// Extracts all image IDs referenced by `page` and replaces the tracked usage for `page_ref`.
    pub fn record_page_usage(&mut self, page_ref: Ref, page: &PageScene) -> Result<(), PdfError> {
        let mut images = BTreeSet::new();
        collect_page_images(&page.items, &mut images, 0)?;
        self.record_page_images(page_ref, images);
        Ok(())
    }

    /// Replaces the tracked image set for `page_ref`, keeping document-wide reference counts exact.
    pub fn record_page_images(&mut self, page_ref: Ref, images: BTreeSet<ImageId>) {
        self.remove_page_usage(page_ref);
        if images.is_empty() {
            return;
        }
        for &image_id in &images {
            *self.image_ref_counts.entry(image_id).or_insert(0) += 1;
        }
        self.page_images.insert(page_ref, images);
    }

    /// Removes all image usage previously recorded for `page_ref`.
    pub fn remove_page_usage(&mut self, page_ref: Ref) {
        let Some(old_images) = self.page_images.remove(&page_ref) else {
            return;
        };
        for image_id in old_images {
            if let Some(count) = self.image_ref_counts.get_mut(&image_id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.image_ref_counts.remove(&image_id);
                }
            }
        }
    }

    /// Returns the sorted set of [`ImageId`] handles currently referenced by at least one page.
    #[must_use]
    pub fn used_images(&self) -> BTreeSet<ImageId> {
        self.image_ref_counts.keys().copied().collect()
    }

    /// Returns the number of unique deduplicated image payloads registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries_by_hash.len()
    }

    /// Returns `true` if no images have been registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries_by_hash.is_empty()
    }
}

fn collect_page_images(
    items: &[SceneItem],
    out: &mut BTreeSet<ImageId>,
    depth: usize,
) -> Result<(), PdfError> {
    if depth > MAX_GROUP_DEPTH {
        return Err(PdfError::Scene(hlx_scene::SceneError::NestingTooDeep {
            max_depth: MAX_GROUP_DEPTH,
        }));
    }
    for item in items {
        match &item.kind {
            SceneKind::Image(image) => {
                out.insert(image.image_id);
            }
            SceneKind::Group(group) => {
                collect_page_images(&group.children, out, depth + 1)?;
            }
            SceneKind::GlyphRun(_) | SceneKind::Path(_) | SceneKind::LinkAnnotation(_) => {}
        }
    }
    Ok(())
}
