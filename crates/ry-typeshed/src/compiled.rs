//! Zero-parse compiled embedded typeshed tables and per-key lazy decoding.
//!
//! All vendored JSON stubs (`base` + 61 packages) and `upstream-versions.json`
//! are compiled by `build.rs` into static binary blobs with zero ELF
//! relocations and zero runtime `serde_json`/`flate2` work.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::codec::{
    BASE_FLAG_AMBIENT, BASE_FLAG_AMBIENT_FUNCTION, BASE_FLAG_HAS_DATASET, BASE_FLAG_HAS_FUNCTION,
    BASE_FLAG_S3_GENERIC, BASE_FLAG_S3_SPLIT_DENYLIST, BASE_FLAG_SCHEMA_SEMANTICS_FN, Decoder,
    fx_hash_bytes_le,
};
use crate::schema::{FunctionSig, Globals, JsonRType, PackageNamespaceInventory, ProvenanceTier};
use crate::standard_packages::{STANDARD_PACKAGES, StandardSymbolFlags};
use crate::{Typeshed, TypeshedIndexCache};

/// Compile-time-validated UTF-8 string pool shared across all 62 stubs.
static STR_POOL: &str = include_str!(concat!(env!("OUT_DIR"), "/strings.txt"));
static STR_OFFSETS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/str_offsets.bin"));
static STUBS_DATA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stubs_data.bin"));
static FN_INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fn_index.bin"));
static DS_INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ds_index.bin"));
static S3_INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/s3_index.bin"));
static GLOBALS_IDS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/globals_ids.bin"));
static STD_PKG_IDS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/std_pkg_ids.bin"));
static BASE_SYMTAB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/base_symtab.bin"));
static BASE_FN_TABLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/base_fn_table.bin"));
static BASE_DS_TABLE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/base_ds_table.bin"));

/// Exact build-time capability flags for an embedded stub.
#[derive(Clone, Copy)]
pub(crate) struct StubFlags {
    pub(crate) injects: bool,
    pub(crate) s3_methods: bool,
    pub(crate) network_call: bool,
    pub(crate) format_template: bool,
    pub(crate) schema_semantics: bool,
    pub(crate) attaches: bool,
    pub(crate) datasets: bool,
}

/// Static descriptor for one compiled embedded stub (`base` or a package).
pub(crate) struct StubSpec {
    pub(crate) name: &'static str,
    pub(crate) schema_version: Option<&'static str>,
    pub(crate) package: Option<&'static str>,
    pub(crate) version: &'static str,
    pub(crate) partial: bool,
    pub(crate) provenance: Option<ProvenanceTier>,
    pub(crate) exports_complete: bool,
    pub(crate) attaches: &'static [&'static str],
    pub(crate) flags: StubFlags,
    pub(crate) fn_range: (u32, u32),
    pub(crate) ds_range: (u32, u32),
    pub(crate) s3_range: (u32, u32),
    pub(crate) ambient_range: (u32, u32),
    pub(crate) ambient_fn_range: (u32, u32),
    pub(crate) s3_generics_range: (u32, u32),
    pub(crate) s3_denylist_range: (u32, u32),
    fn_cache: OnceLock<Box<[OnceLock<Box<FunctionSig>>]>>,
    ds_cache: OnceLock<Box<[OnceLock<Box<JsonRType>>]>>,
    s3_cache: OnceLock<Box<[OnceLock<Box<FunctionSig>>]>>,
    cache: OnceLock<Typeshed>,
}

impl StubSpec {
    #[allow(clippy::too_many_arguments)]
    const fn new(
        name: &'static str,
        schema_version: Option<&'static str>,
        package: Option<&'static str>,
        version: &'static str,
        partial: bool,
        provenance: Option<ProvenanceTier>,
        exports_complete: bool,
        attaches: &'static [&'static str],
        flags: StubFlags,
        fn_range: (u32, u32),
        ds_range: (u32, u32),
        s3_range: (u32, u32),
        ambient_range: (u32, u32),
        ambient_fn_range: (u32, u32),
        s3_generics_range: (u32, u32),
        s3_denylist_range: (u32, u32),
    ) -> Self {
        Self {
            name,
            schema_version,
            package,
            version,
            partial,
            provenance,
            exports_complete,
            attaches,
            flags,
            fn_range,
            ds_range,
            s3_range,
            ambient_range,
            ambient_fn_range,
            s3_generics_range,
            s3_denylist_range,
            fn_cache: OnceLock::new(),
            ds_cache: OnceLock::new(),
            s3_cache: OnceLock::new(),
            cache: OnceLock::new(),
        }
    }

    #[inline]
    fn get_or_decode_fn(&'static self, global_idx: usize) -> &'static FunctionSig {
        let local_idx = global_idx - (self.fn_range.0 as usize);
        let slots = self.fn_cache.get_or_init(|| {
            let len = (self.fn_range.1 - self.fn_range.0) as usize;
            (0..len).map(|_| OnceLock::new()).collect()
        });
        slots[local_idx]
            .get_or_init(|| {
                let data_off = read_u32(FN_INDEX, global_idx * 8 + 4) as usize;
                let mut dec = Decoder::new(STUBS_DATA, data_off, str_by_id);
                Box::new(dec.decode_sig())
            })
            .as_ref()
    }

    #[inline]
    fn get_or_decode_ds(&'static self, global_idx: usize) -> &'static JsonRType {
        let local_idx = global_idx - (self.ds_range.0 as usize);
        let slots = self.ds_cache.get_or_init(|| {
            let len = (self.ds_range.1 - self.ds_range.0) as usize;
            (0..len).map(|_| OnceLock::new()).collect()
        });
        slots[local_idx]
            .get_or_init(|| {
                let data_off = read_u32(DS_INDEX, global_idx * 8 + 4) as usize;
                let mut dec = Decoder::new(STUBS_DATA, data_off, str_by_id);
                Box::new(dec.decode_rtype())
            })
            .as_ref()
    }

    #[inline]
    fn get_or_decode_s3(&'static self, global_idx: usize) -> &'static FunctionSig {
        let local_idx = global_idx - (self.s3_range.0 as usize);
        let slots = self.s3_cache.get_or_init(|| {
            let len = (self.s3_range.1 - self.s3_range.0) as usize;
            (0..len).map(|_| OnceLock::new()).collect()
        });
        slots[local_idx]
            .get_or_init(|| {
                let data_off = read_u32(S3_INDEX, global_idx * 12 + 8) as usize;
                let mut dec = Decoder::new(STUBS_DATA, data_off, str_by_id);
                Box::new(dec.decode_sig())
            })
            .as_ref()
    }

    pub(crate) fn load(&'static self) -> &'static Typeshed {
        self.cache.get_or_init(|| {
            let mut stub = materialize_stub(self, false);
            stub.freeze_immutable();
            stub
        })
    }
}

/// `(exports, lazydata, internals)` ID ranges inside `STD_PKG_IDS`.
pub(crate) type StdPkgRanges = ((u32, u32), (u32, u32), (u32, u32));

include!(concat!(env!("OUT_DIR"), "/packages.rs"));

#[inline]
fn read_u32(bytes: &[u8], byte_offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[byte_offset],
        bytes[byte_offset + 1],
        bytes[byte_offset + 2],
        bytes[byte_offset + 3],
    ])
}

#[inline]
pub(crate) fn str_by_id(id: u32) -> &'static str {
    let off = (id as usize) * 4;
    let start = read_u32(STR_OFFSETS, off) as usize;
    let end = read_u32(STR_OFFSETS, off + 4) as usize;
    &STR_POOL[start..end]
}

#[inline]
fn probe_open_table(table: &[u8], slots: usize, name: &str) -> Option<u32> {
    let mask = slots - 1;
    let mut slot = (fx_hash_bytes_le(name.as_bytes()) as usize) & mask;
    loop {
        let off = slot * 8;
        let str_id = read_u32(table, off);
        if str_id == u32::MAX {
            return None;
        }
        if str_by_id(str_id) == name {
            return Some(read_u32(table, off + 4));
        }
        slot = (slot + 1) & mask;
    }
}

#[inline]
fn base_sym_flags(name: &str) -> u32 {
    probe_open_table(BASE_SYMTAB, BASE_SYMTAB_SLOTS, name).unwrap_or(0)
}

#[inline]
pub(crate) fn base_standard_symbol_flags(name: &str) -> StandardSymbolFlags {
    let bits = base_sym_flags(name);
    StandardSymbolFlags::from_raw(
        (bits & 0x7f) as u8,
        ((bits >> 7) & 0x7f) as u8,
        ((bits >> 14) & 0x7f) as u8,
    )
}

#[inline]
pub(crate) fn base_has_ambient(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_AMBIENT) != 0
}

#[inline]
pub(crate) fn base_has_ambient_function(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_AMBIENT_FUNCTION) != 0
}

#[inline]
pub(crate) fn base_has_s3_generic(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_S3_GENERIC) != 0
}

#[inline]
pub(crate) fn base_has_s3_split_denylist(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_S3_SPLIT_DENYLIST) != 0
}

#[inline]
pub(crate) fn base_has_schema_semantics_fn(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_SCHEMA_SEMANTICS_FN) != 0
}

#[inline]
pub(crate) fn base_has_function(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_HAS_FUNCTION) != 0
}

#[inline]
pub(crate) fn base_has_dataset(name: &str) -> bool {
    (base_sym_flags(name) & BASE_FLAG_HAS_DATASET) != 0
}

#[inline]
fn binary_search_pair_index(index_bytes: &[u8], range: (u32, u32), key: &str) -> Option<usize> {
    let mut lo = range.0 as usize;
    let mut hi = range.1 as usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let name = str_by_id(read_u32(index_bytes, mid * 8));
        match name.cmp(key) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

#[inline]
fn binary_search_s3_index(range: (u32, u32), generic: &str, class: &str) -> Option<usize> {
    let mut lo = range.0 as usize;
    let mut hi = range.1 as usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = mid * 12;
        let g = str_by_id(read_u32(S3_INDEX, off));
        let cmp = g
            .cmp(generic)
            .then_with(|| str_by_id(read_u32(S3_INDEX, off + 4)).cmp(class));
        match cmp {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

#[inline]
pub(crate) fn base_function(name: &str) -> Option<&'static FunctionSig> {
    let global_idx = probe_open_table(BASE_FN_TABLE, BASE_FN_TABLE_SLOTS, name)? as usize;
    Some(BASE_SPEC.get_or_decode_fn(global_idx))
}

#[inline]
pub(crate) fn base_dataset(name: &str) -> Option<&'static JsonRType> {
    let global_idx = probe_open_table(BASE_DS_TABLE, BASE_DS_TABLE_SLOTS, name)? as usize;
    Some(BASE_SPEC.get_or_decode_ds(global_idx))
}

#[inline]
pub(crate) fn base_has_s3_method(generic: &str, class: &str) -> bool {
    binary_search_s3_index(BASE_SPEC.s3_range, generic, class).is_some()
}

#[inline]
pub(crate) fn base_s3_method(generic: &str, class: &str) -> Option<&'static FunctionSig> {
    let idx = binary_search_s3_index(BASE_SPEC.s3_range, generic, class)?;
    Some(BASE_SPEC.get_or_decode_s3(idx))
}

pub(crate) fn base_standard_package_exports(package: &str) -> Vec<&'static str> {
    let Some(idx) = STANDARD_PACKAGES.iter().position(|&p| p == package) else {
        return Vec::new();
    };
    let ((es, ee), (ls, le), _) = BASE_STD_RANGES[idx];
    let mut out = Vec::with_capacity(((ee - es) + (le - ls)) as usize);
    for i in es..ee {
        out.push(str_by_id(read_u32(STD_PKG_IDS, (i as usize) * 4)));
    }
    for i in ls..le {
        out.push(str_by_id(read_u32(STD_PKG_IDS, (i as usize) * 4)));
    }
    out
}

#[inline]
pub(crate) fn find_package_spec(name: &str) -> Option<&'static StubSpec> {
    PACKAGE_SPECS
        .binary_search_by_key(&name, |spec| spec.name)
        .ok()
        .map(|index| &PACKAGE_SPECS[index])
}

#[inline]
pub(crate) fn package_has_function(package: &str, name: &str) -> bool {
    find_package_spec(package)
        .is_some_and(|spec| binary_search_pair_index(FN_INDEX, spec.fn_range, name).is_some())
}

#[inline]
pub(crate) fn package_function(package: &str, name: &str) -> Option<&'static FunctionSig> {
    package_function_with_name(package, name).map(|(sig, _)| sig)
}

#[inline]
pub(crate) fn package_function_with_name(
    package: &str,
    name: &str,
) -> Option<(&'static FunctionSig, &'static str)> {
    let spec = find_package_spec(package)?;
    let idx = binary_search_pair_index(FN_INDEX, spec.fn_range, name)?;
    Some((spec.get_or_decode_fn(idx), spec.name))
}

#[inline]
pub(crate) fn package_has_dataset(package: &str, name: &str) -> bool {
    find_package_spec(package).is_some_and(|spec| {
        spec.flags.datasets && binary_search_pair_index(DS_INDEX, spec.ds_range, name).is_some()
    })
}

#[inline]
pub(crate) fn package_dataset(package: &str, name: &str) -> Option<&'static JsonRType> {
    let spec = find_package_spec(package)?;
    if !spec.flags.datasets {
        return None;
    }
    let idx = binary_search_pair_index(DS_INDEX, spec.ds_range, name)?;
    Some(spec.get_or_decode_ds(idx))
}

#[inline]
pub(crate) fn package_s3_method(
    package: &str,
    generic: &str,
    class: &str,
) -> Option<&'static FunctionSig> {
    let spec = find_package_spec(package)?;
    if !spec.flags.s3_methods {
        return None;
    }
    let idx = binary_search_s3_index(spec.s3_range, generic, class)?;
    Some(spec.get_or_decode_s3(idx))
}

/// Iterator over all static binding names (functions, datasets, ambient
/// functions) declared by an embedded package, without decoding any signatures.
pub(crate) fn package_binding_names(package: &str) -> Option<impl Iterator<Item = &'static str>> {
    let spec = find_package_spec(package)?;
    let fns =
        (spec.fn_range.0..spec.fn_range.1).map(|i| str_by_id(read_u32(FN_INDEX, (i as usize) * 8)));
    let ds =
        (spec.ds_range.0..spec.ds_range.1).map(|i| str_by_id(read_u32(DS_INDEX, (i as usize) * 8)));
    let amb = (spec.ambient_fn_range.0..spec.ambient_fn_range.1)
        .map(|i| str_by_id(read_u32(GLOBALS_IDS, (i as usize) * 4)));
    Some(fns.chain(ds).chain(amb))
}

#[inline]
pub(crate) fn audited_version(package: &str) -> Option<&'static str> {
    AUDITED_VERSIONS
        .binary_search_by_key(&package, |&(pkg, _)| pkg)
        .ok()
        .map(|idx| AUDITED_VERSIONS[idx].1)
}

fn read_str_vec_range(bytes: &[u8], range: (u32, u32)) -> Vec<String> {
    let mut out = Vec::with_capacity((range.1 - range.0) as usize);
    for i in range.0..range.1 {
        out.push(str_by_id(read_u32(bytes, (i as usize) * 4)).to_owned());
    }
    out
}

fn read_str_set_range(bytes: &[u8], range: (u32, u32)) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for i in range.0..range.1 {
        out.insert(str_by_id(read_u32(bytes, (i as usize) * 4)).to_owned());
    }
    out
}

/// Materialize a complete [`Typeshed`] struct from the compiled binary tables.
/// Used by cold callers (`load_base`, `load_base_cached`, `load_package`,
/// `ry explain typeshed`, drift/trust degradation, and tests).
pub(crate) fn materialize_stub(spec: &StubSpec, is_base: bool) -> Typeshed {
    let mut functions = BTreeMap::new();
    for i in spec.fn_range.0..spec.fn_range.1 {
        let idx = i as usize;
        let name = str_by_id(read_u32(FN_INDEX, idx * 8)).to_owned();
        let data_off = read_u32(FN_INDEX, idx * 8 + 4) as usize;
        let mut dec = Decoder::new(STUBS_DATA, data_off, str_by_id);
        functions.insert(name, dec.decode_sig());
    }
    let mut datasets = BTreeMap::new();
    for i in spec.ds_range.0..spec.ds_range.1 {
        let idx = i as usize;
        let name = str_by_id(read_u32(DS_INDEX, idx * 8)).to_owned();
        let data_off = read_u32(DS_INDEX, idx * 8 + 4) as usize;
        let mut dec = Decoder::new(STUBS_DATA, data_off, str_by_id);
        datasets.insert(name, dec.decode_rtype());
    }
    let mut s3_methods = BTreeMap::new();
    for i in spec.s3_range.0..spec.s3_range.1 {
        let idx = i as usize;
        let off = idx * 12;
        let generic = str_by_id(read_u32(S3_INDEX, off)).to_owned();
        let class = str_by_id(read_u32(S3_INDEX, off + 4)).to_owned();
        let data_off = read_u32(S3_INDEX, off + 8) as usize;
        let mut dec = Decoder::new(STUBS_DATA, data_off, str_by_id);
        s3_methods.insert((generic, class), dec.decode_sig());
    }
    let globals = Globals {
        ambient: read_str_vec_range(GLOBALS_IDS, spec.ambient_range),
        ambient_functions: read_str_vec_range(GLOBALS_IDS, spec.ambient_fn_range),
        s3_generics: read_str_vec_range(GLOBALS_IDS, spec.s3_generics_range),
        s3_split_denylist: read_str_vec_range(GLOBALS_IDS, spec.s3_denylist_range),
    };
    let mut standard_packages = BTreeMap::new();
    if is_base {
        for (idx, &pkg) in STANDARD_PACKAGES.iter().enumerate() {
            let (exp_r, lazy_r, int_r) = BASE_STD_RANGES[idx];
            if exp_r.0 != exp_r.1 || lazy_r.0 != lazy_r.1 || int_r.0 != int_r.1 {
                standard_packages.insert(
                    pkg.to_owned(),
                    PackageNamespaceInventory {
                        exports: read_str_set_range(STD_PKG_IDS, exp_r),
                        lazydata: read_str_set_range(STD_PKG_IDS, lazy_r),
                        internals: read_str_set_range(STD_PKG_IDS, int_r),
                    },
                );
            }
        }
    }
    Typeshed {
        schema_version: spec.schema_version.map(str::to_owned),
        package: spec.package.map(str::to_owned),
        version: spec.version.to_owned(),
        partial: spec.partial,
        provenance: spec.provenance,
        exports_complete: spec.exports_complete,
        functions,
        globals,
        datasets,
        s3_methods,
        attaches: spec.attaches.iter().map(|&s| s.to_owned()).collect(),
        standard_packages,
        degraded: false,
        indexes: TypeshedIndexCache::default(),
    }
}
