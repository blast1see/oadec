//! The memory the check of a DAMF set may hold at one time. What is counted is
//! what the allocator gives, and not what is used of it: the capacity of a
//! list, and a share of its nodes for each entry of a map.
//!
//! While events in order are read, what is counted only grows, and which list
//! grew last makes no difference to it. So a set whose events are in order
//! never counts for more than the same events in another order.

use super::{CheckError, MAX_HELD, too_many};

/// The bytes an allocation of `bytes` takes: they are given in steps of 16,
/// with as many for the allocator itself.
pub(super) const fn allocated(bytes: usize) -> usize {
    match bytes {
        0 => 0,
        _ => bytes.next_multiple_of(16) + 16,
    }
}

/// The bytes a list of `capacity` items takes.
pub(super) const fn list_of<T>(capacity: usize) -> usize {
    allocated(capacity * size_of::<T>())
}

/// The most an entry of a `BTreeMap` takes: a node has room for eleven, and
/// all but the root hold five or more.
pub(super) const fn entry<K, V>() -> usize {
    (size_of::<K>() + size_of::<V>()) * 11 / 5 + 16
}

/// The bytes a list that grew to `capacity` counts for: its own, and those of
/// its old room, which was there beside the new one.
const fn grown<T>(capacity: usize) -> usize {
    list_of::<T>(capacity) + list_of::<T>(capacity / 2)
}

#[derive(Debug)]
pub(super) struct Budget {
    left: usize,
}

impl Budget {
    pub(super) const fn new(bytes: usize) -> Self {
        Self { left: bytes }
    }

    pub(super) fn take(&mut self, bytes: usize) -> Result<(), CheckError> {
        self.left = self.left.checked_sub(bytes).ok_or_else(|| {
            too_many(
                "bytes held of a DAMF set at one time (events in the order of samplePos take the least)",
                MAX_HELD,
            )
        })?;
        Ok(())
    }

    pub(super) const fn give(&mut self, bytes: usize) {
        self.left += bytes;
    }

    /// Adds `item` to `list`, which is given back with [`Self::free`].
    pub(super) fn push<T>(&mut self, list: &mut Vec<T>, item: T) -> Result<(), CheckError> {
        let old = list.capacity();
        if list.len() == old {
            let new = (2 * old).max(4);
            self.take(grown::<T>(new) - grown::<T>(old))?;
            list.reserve_exact(new - old);
        }
        list.push(item);
        Ok(())
    }

    pub(super) fn free<T>(&mut self, list: Vec<T>) {
        self.give(grown::<T>(list.capacity()));
    }
}
