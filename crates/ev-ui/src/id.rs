//! Node identity. An [`Id`] is a 64-bit hash of a key, combined with the
//! enclosing id scope, so the same key in two scopes names two nodes.
//!
//! Limits: ids are hashes; a collision between two live ids merges their
//! retained state. Ids must be unique among the nodes of one frame.

/// Stable identity of a node across frames. Built from a compile-time or
/// run-time key, combined with the enclosing id scope.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Id(u64);

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// The id of the root scope; top-level nodes live in it.
pub(crate) const ROOT: Id = Id(0);

impl Id {
    /// An id from a key; FNV-1a, evaluated at compile time for literals,
    /// so `Id::new("send")` costs nothing at run time.
    pub const fn new(key: &str) -> Id {
        let bytes = key.as_bytes();
        let mut hash = FNV_OFFSET;
        let mut i = 0;
        while i < bytes.len() {
            hash ^= bytes[i] as u64;
            hash = hash.wrapping_mul(FNV_PRIME);
            i += 1;
        }
        Id(hash)
    }

    /// A derived id for the `index`th item of a repeated group.
    #[must_use]
    pub const fn with(self, index: u64) -> Id {
        Id(fold(self.0, index.wrapping_add(1)))
    }

    /// The raw hash, for tables.
    pub(crate) const fn raw(self) -> u64 {
        self.0
    }

    /// The id `id` names inside `scope`. The root scope keeps ids as
    /// written, so top-level ids are the ones the application wrote. A
    /// node's id is the scope of its children: the full id of a node
    /// declared as `b` inside a container `a` at the top level is
    /// `Id::within(Id::new("a"), Id::new("b"))`.
    pub const fn within(scope: Id, id: Id) -> Id {
        if scope.0 == 0 {
            id
        } else {
            Id(fold(scope.0, id.0))
        }
    }
}

/// A multiply-fold mix; not symmetric, so `(a, b)` and `(b, a)` differ.
const fn fold(a: u64, b: u64) -> u64 {
    let wide = ((a ^ 0x9E37_79B9_7F4A_7C15) as u128) * ((b | 1).wrapping_mul(FNV_PRIME) as u128);
    #[allow(clippy::cast_possible_truncation)] // folding the halves is the point
    let folded = (wide as u64) ^ ((wide >> 64) as u64);
    folded ^ b.rotate_left(17)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEND: Id = Id::new("send");

    #[test]
    fn new_is_const_and_stable() {
        assert_eq!(SEND, Id::new("send"));
        assert_ne!(SEND, Id::new("sent"));
        // the FNV-1a reference value for "a"
        assert_eq!(Id::new("a").raw(), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn with_distinguishes_indices() {
        let item = Id::new("item");
        assert_ne!(item.with(0), item.with(1));
        assert_ne!(item.with(0), item);
        assert_eq!(item.with(7), item.with(7));
    }

    #[test]
    fn scopes_separate_equal_keys() {
        let (a, b, key) = (Id::new("a"), Id::new("b"), Id::new("name"));
        assert_eq!(Id::within(ROOT, key), key);
        assert_ne!(Id::within(a, key), Id::within(b, key));
        assert_ne!(Id::within(a, key), key);
    }
}
