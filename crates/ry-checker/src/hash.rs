//! Fast hashing for identifier-keyed maps.

use super::*;

/// Re-exported FxHash-style hasher for checker-internal maps keyed by short
/// source identifiers.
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
pub(crate) use ry_typeshed::FxHasher;

/// Map/set aliases with [`FxHasher`]; see the hasher's doc comment for
/// why the checker uses them for identifier-keyed collections.
pub(crate) type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

pub(crate) type FxSet<K> = HashSet<K, std::hash::BuildHasherDefault<FxHasher>>;

/// A persistent [`FxMap`]: `clone` is O(1) and shares structure, so entering
/// a child frame does not copy every enclosing binding (issue #697).
pub(crate) type PersistentMap<K, V> = imbl::GenericHashMap<
    K,
    V,
    std::hash::BuildHasherDefault<FxHasher>,
    imbl::shared_ptr::DefaultSharedPtr,
>;
