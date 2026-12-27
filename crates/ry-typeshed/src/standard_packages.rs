//! Symbol ownership across R's seven standard packages (`base`, `datasets`,
//! `grDevices`, `graphics`, `methods`, `stats`, `utils`).
//!
//! A user base stub may omit the optional `standard_packages` schema field;
//! the embedded `base.json` inventories then answer for the missing packages.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::{PackageNamespaceInventory, load_base_cached};

/// The seven standard R packages bundled in `base.json`.
pub const STANDARD_PACKAGES: &[&str] = &[
    "base",
    "datasets",
    "grDevices",
    "graphics",
    "methods",
    "stats",
    "utils",
];

/// FxHash-style 64-bit hasher (the rustc-hash algorithm) for internal maps
/// keyed by short R identifiers and package/symbol names.
#[derive(Default)]
pub struct FxHasher(u64);

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
            self.add(u64::from_ne_bytes(*chunk));
            bytes = rest;
        }
        if let Some((chunk, rest)) = bytes.split_first_chunk::<4>() {
            self.add(u64::from(u32::from_ne_bytes(*chunk)));
            bytes = rest;
        }
        if let Some((chunk, rest)) = bytes.split_first_chunk::<2>() {
            self.add(u64::from(u16::from_ne_bytes(*chunk)));
            bytes = rest;
        }
        if let Some(&byte) = bytes.first() {
            self.add(u64::from(byte));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(crate) type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

/// Bitmask of membership for one symbol across R's seven standard packages in
/// [`STANDARD_PACKAGES`] order (`base`, `datasets`, `grDevices`, `graphics`,
/// `methods`, `stats`, `utils`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StandardSymbolFlags {
    exports: u8,
    lazydata: u8,
    internals: u8,
}

impl StandardSymbolFlags {
    pub const EMPTY: Self = Self {
        exports: 0,
        lazydata: 0,
        internals: 0,
    };

    /// Whether `base` exports (or exposes as lazydata) this symbol.
    #[inline]
    pub const fn is_base_export(self) -> bool {
        ((self.exports | self.lazydata) & 1) != 0
    }

    /// Whether `package::symbol` is exported (or lazydata) by `package`.
    #[inline]
    pub fn has_export(self, package: &str) -> bool {
        package_bit(package).is_some_and(|bit| ((self.exports | self.lazydata) & bit) != 0)
    }

    /// Whether `package:::symbol` exists inside `package`'s namespace
    /// (exported or internal, excluding lazydata).
    #[inline]
    pub fn has_namespace_member(self, package: &str) -> bool {
        package_bit(package).is_some_and(|bit| ((self.exports | self.internals) & bit) != 0)
    }

    /// First standard package in `base` -> `datasets` -> `grDevices` ->
    /// `graphics` -> `methods` -> `stats` -> `utils` order whose `exports` or
    /// `lazydata` contain this symbol.
    #[inline]
    pub fn export_owner(self) -> Option<&'static str> {
        let mask = self.exports | self.lazydata;
        (mask != 0).then(|| STANDARD_PACKAGES[mask.trailing_zeros() as usize])
    }

    /// Whether any of the seven standard packages contains this symbol in its
    /// namespace (`exports` or `internals`).
    #[inline]
    pub const fn is_any_namespace_member(self) -> bool {
        (self.exports | self.internals) != 0
    }
}

#[inline]
pub(crate) fn package_bit(package: &str) -> Option<u8> {
    match package {
        "base" => Some(1 << 0),
        "datasets" => Some(1 << 1),
        "grDevices" => Some(1 << 2),
        "graphics" => Some(1 << 3),
        "methods" => Some(1 << 4),
        "stats" => Some(1 << 5),
        "utils" => Some(1 << 6),
        _ => None,
    }
}

/// The embedded base stub's inventory for one standard package.
pub(crate) fn builtin_inventory(package: &str) -> Option<&'static PackageNamespaceInventory> {
    load_base_cached().ok()?.standard_packages.get(package)
}

pub(crate) fn builtin_symbol_flags(symbol: &str) -> StandardSymbolFlags {
    match load_base_cached() {
        // The emptiness check stops recursion through `standard_symbol_flags`
        // if the embedded stub ever ships without inventories.
        Ok(base) if !base.standard_packages.is_empty() => base.standard_symbol_flags(symbol),
        _ => StandardSymbolFlags::EMPTY,
    }
}

pub(crate) fn symbol_flags_from_map(
    standard_packages: &BTreeMap<String, PackageNamespaceInventory>,
    use_builtin_fallback: bool,
    symbol: &str,
) -> StandardSymbolFlags {
    let builtin = if use_builtin_fallback {
        builtin_symbol_flags(symbol)
    } else {
        StandardSymbolFlags::EMPTY
    };
    let mut flags = StandardSymbolFlags::EMPTY;
    for (idx, &pkg) in STANDARD_PACKAGES.iter().enumerate() {
        let bit = 1u8 << idx;
        if let Some(inv) = standard_packages.get(pkg) {
            if inv.exports.contains(symbol) {
                flags.exports |= bit;
            }
            if inv.lazydata.contains(symbol) {
                flags.lazydata |= bit;
            }
            if inv.internals.contains(symbol) {
                flags.internals |= bit;
            }
        } else if use_builtin_fallback {
            flags.exports |= builtin.exports & bit;
            flags.lazydata |= builtin.lazydata & bit;
            flags.internals |= builtin.internals & bit;
        }
    }
    flags
}

pub(crate) fn build_custom_index(
    standard_packages: &BTreeMap<String, PackageNamespaceInventory>,
    use_builtin_fallback: bool,
) -> FxHashMap<String, StandardSymbolFlags> {
    let mut map: FxHashMap<String, StandardSymbolFlags> =
        FxHashMap::with_capacity_and_hasher(5120, BuildHasherDefault::default());
    for (idx, &pkg) in STANDARD_PACKAGES.iter().enumerate() {
        let bit = 1u8 << idx;
        let inventory = standard_packages.get(pkg).or_else(|| {
            use_builtin_fallback
                .then(|| builtin_inventory(pkg))
                .flatten()
        });
        let Some(inv) = inventory else {
            continue;
        };
        for sym in &inv.exports {
            map.entry(sym.clone()).or_default().exports |= bit;
        }
        for sym in &inv.lazydata {
            map.entry(sym.clone()).or_default().lazydata |= bit;
        }
        for sym in &inv.internals {
            map.entry(sym.clone()).or_default().internals |= bit;
        }
    }
    map
}
