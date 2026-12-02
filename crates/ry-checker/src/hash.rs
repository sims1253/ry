//! Fast hashing for identifier-keyed maps.

use super::*;

/// FxHash-style hasher (the rustc-hash algorithm) for checker-internal
/// maps keyed by short source identifiers.
///
/// Inference clones [`Scope`] for every branch merge and speculative
/// walk, re-hashing every binding name each time; with SipHash that
/// hashing shows up as a top cost in profiles of large projects. FxHash
/// trades SipHash's collision guarantees (irrelevant here: keys are
/// identifiers from the project's own sources, not adversarial input)
/// for roughly an order of magnitude fewer instructions per key.
/// Lookup results are identical to any other hasher, and diagnostics
/// are order-sorted before printing, so observable behavior is
/// unchanged.
#[derive(Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, value: u64) {
        self.hash = (self.hash.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while rest.len() >= 8 {
            self.add_to_hash(u64::from_ne_bytes(rest[..8].try_into().unwrap()));
            rest = &rest[8..];
        }
        if rest.len() >= 4 {
            self.add_to_hash(u32::from_ne_bytes(rest[..4].try_into().unwrap()) as u64);
            rest = &rest[4..];
        }
        if rest.len() >= 2 {
            self.add_to_hash(u16::from_ne_bytes(rest[..2].try_into().unwrap()) as u64);
            rest = &rest[2..];
        }
        if !rest.is_empty() {
            self.add_to_hash(rest[0] as u64);
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add_to_hash(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

/// Map/set aliases with [`FxHasher`]; see the hasher's doc comment for
/// why the checker uses them for identifier-keyed collections.
pub type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

pub type FxSet<K> = HashSet<K, std::hash::BuildHasherDefault<FxHasher>>;

/// A persistent [`FxMap`]: `clone` is O(1) and shares structure, so entering
/// a child frame does not copy every enclosing binding (issue #697).
pub type PersistentMap<K, V> = imbl::GenericHashMap<
    K,
    V,
    std::hash::BuildHasherDefault<FxHasher>,
    imbl::shared_ptr::DefaultSharedPtr,
>;
