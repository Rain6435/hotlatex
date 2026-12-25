use pdf_writer::Ref;

use crate::error::PdfError;

/// Highest indirect object number that [`ObjIdAllocator`] may issue.
///
/// Reserved below `i32::MAX` so that `/Size = max_obj_id + 1` always fits in a signed 32-bit
/// PDF integer (`pdf_writer::Ref` and trailer `/Size`).
pub const MAX_OBJECT_ID: i32 = i32::MAX - 1;

/// Monotonic indirect object ID allocator for a single live PDF session.
///
/// Object number `0` is permanently reserved as the free-list head per ISO 32000-2 §7.5.4.
/// Freed object numbers are never reused during a live session, keeping every object at
/// generation `0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjIdAllocator {
    next_id: i32,
}

impl Default for ObjIdAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl ObjIdAllocator {
    /// Creates a new allocator starting at object ID `1`.
    #[must_use]
    pub const fn new() -> Self {
        Self { next_id: 1 }
    }

    /// Creates an allocator resuming at `next_id`.
    ///
    /// Returns [`PdfError::ObjectIdExhausted`] if `next_id` is outside `1..=i32::MAX`.
    pub fn starting_at(next_id: i32) -> Result<Self, PdfError> {
        if !(1..=i32::MAX).contains(&next_id) {
            return Err(PdfError::ObjectIdExhausted);
        }
        Ok(Self { next_id })
    }

    /// Allocates the next fresh indirect object [`Ref`].
    pub fn alloc(&mut self) -> Result<Ref, PdfError> {
        if self.next_id > MAX_OBJECT_ID {
            return Err(PdfError::ObjectIdExhausted);
        }
        let id = self.next_id;
        self.next_id = id + 1;
        Ok(Ref::new(id))
    }

    /// Atomically allocates `count` consecutive indirect object [`Ref`]s.
    ///
    /// If insufficient capacity remains, returns [`PdfError::ObjectIdExhausted`] without
    /// advancing the allocator.
    pub fn alloc_n(&mut self, count: usize) -> Result<Vec<Ref>, PdfError> {
        if count > self.remaining() {
            return Err(PdfError::ObjectIdExhausted);
        }
        let mut refs = Vec::with_capacity(count);
        for _ in 0..count {
            let id = self.next_id;
            self.next_id = id + 1;
            refs.push(Ref::new(id));
        }
        Ok(refs)
    }

    /// Returns the next object number to be allocated, which equals `max_obj_id + 1` for the
    /// trailer `/Size` entry.
    #[must_use]
    pub const fn next_id(&self) -> i32 {
        self.next_id
    }

    /// Returns the total number of indirect object IDs allocated so far.
    #[must_use]
    pub const fn allocated_count(&self) -> u32 {
        (self.next_id - 1) as u32
    }

    /// Returns the number of object IDs that can still be allocated before exhaustion.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        let diff = (MAX_OBJECT_ID as i64) - (self.next_id as i64) + 1;
        if diff <= 0 { 0 } else { diff as usize }
    }

    /// Returns the highest allocated [`Ref`], or `None` if nothing has been allocated yet.
    #[must_use]
    pub const fn max_allocated(&self) -> Option<Ref> {
        if self.next_id > 1 {
            Some(Ref::new(self.next_id - 1))
        } else {
            None
        }
    }
}
