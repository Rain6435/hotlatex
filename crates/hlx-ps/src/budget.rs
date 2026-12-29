//! What a figure may use up, counted where the memory and the work are.
//!
//! A figure runs on one thread, from [`reset`] to its end, so the counters belong to the thread.

use std::cell::{Cell, RefCell};
use std::ops::Deref;

/// Bytes that all values, paths and files of a figure may have at a time.
pub(crate) const MAX_BYTES: usize = if cfg!(test) { 20 << 20 } else { 1 << 30 };

thread_local! {
    static WORK: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
    static HELD: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn reset() {
    WORK.set(0);
    BYTES.set(0);
    HELD.set(0);
}

/// Counts steps that go into one value, such as a copy of a long string.
pub(crate) fn work(steps: usize) {
    WORK.set(WORK.get().saturating_add(steps as u64));
}

/// All steps that were counted here.
pub(crate) fn worked() -> u64 {
    WORK.get()
}

/// Bytes that are left.
pub(crate) fn room() -> usize {
    MAX_BYTES.saturating_sub(BYTES.get())
}

/// Bytes that count until it is dropped.
#[derive(Debug, Default)]
pub(crate) struct Charge(Cell<usize>);

impl Charge {
    pub(crate) fn new(bytes: usize) -> Self {
        let charge = Self::default();
        charge.set(bytes);
        charge
    }

    pub(crate) fn set(&self, bytes: usize) {
        let before = self.0.replace(bytes);
        BYTES.set(BYTES.get().saturating_sub(before).saturating_add(bytes));
    }

    pub(crate) fn add(&self, bytes: usize) {
        self.set(self.0.get().saturating_add(bytes));
    }
}

impl Clone for Charge {
    fn clone(&self) -> Self {
        Self::new(self.0.get())
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// Contents of a value that others may share.
pub(crate) struct Held<T> {
    cell: RefCell<T>,
    pub(crate) charge: Charge,
    /// Its number, which is the same in every run, unlike its address.
    pub(crate) id: usize,
}

impl<T> Held<T> {
    pub(crate) fn new(value: T, bytes: usize) -> Self {
        let id = HELD.get();
        HELD.set(id + 1);
        Self {
            cell: RefCell::new(value),
            // What each value takes besides its contents.
            charge: Charge::new(bytes.saturating_add(64)),
            id,
        }
    }
}

impl<T> Deref for Held<T> {
    type Target = RefCell<T>;

    fn deref(&self) -> &RefCell<T> {
        &self.cell
    }
}
