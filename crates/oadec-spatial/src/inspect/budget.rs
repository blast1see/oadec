//! The memory the check of a DAMF set may hold at one time. What is counted is
//! what the allocator gives, and not what is used of it: the capacity of a
//! list, and a share of its nodes for each entry of a map.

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
                "bytes held of a DAMF set at one time (sort the events by samplePos)",
                MAX_HELD,
            )
        })?;
        Ok(())
    }

    pub(super) const fn give(&mut self, bytes: usize) {
        self.left += bytes;
    }

    /// Adds `item` to `list`. While a list grows its old room is there beside
    /// the new one.
    pub(super) fn push<T>(&mut self, list: &mut Vec<T>, item: T) -> Result<(), CheckError> {
        let old = list.capacity();
        if list.len() == old {
            let new = (2 * old).max(4);
            self.take(list_of::<T>(new))?;
            list.reserve_exact(new - old);
            self.give(list_of::<T>(old));
        }
        list.push(item);
        Ok(())
    }
}
