//! Compile every vendored typeshed stub and `upstream-versions.json` into
//! zero-parse static tables and a compact indexed binary database.

#[allow(dead_code)]
#[path = "src/schema.rs"]
mod schema;

#[allow(dead_code)]
#[path = "src/codec.rs"]
mod codec;

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use codec::{
    BASE_FLAG_AMBIENT, BASE_FLAG_AMBIENT_FUNCTION, BASE_FLAG_HAS_DATASET, BASE_FLAG_HAS_FUNCTION,
    BASE_FLAG_S3_GENERIC, BASE_FLAG_S3_SPLIT_DENYLIST, BASE_FLAG_SCHEMA_SEMANTICS_FN, Encoder,
    fx_hash_bytes_le,
};
use schema::{EvalMode, FunctionSig, ProvenanceTier, RawFile};

const STANDARD_PACKAGES: [&str; 7] = [
    "base",
    "datasets",
    "grDevices",
    "graphics",
    "methods",
    "stats",
    "utils",
];

struct StubFlags {
    injects: bool,
    s3_methods: bool,
    network_call: bool,
    format_template: bool,
    schema_semantics: bool,
    attaches: bool,
    datasets: bool,
}

struct ParsedStub {
    stem: String,
    raw: RawFile,
    s3_methods: BTreeMap<(String, String), FunctionSig>,
    flags: StubFlags,
}

fn stub_paths(dir: &Path, paths: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for entry in fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
    {
        let path = entry.expect("read vendor entry").path();
        if path.is_dir() {
            stub_paths(&path, paths);
        } else if path.extension().is_some_and(|ext| ext == "json") {
            println!("cargo:rerun-if-changed={}", path.display());
            paths.push(path);
        }
    }
}

struct StringPoolBuilder {
    counts: HashMap<String, usize>,
}

impl StringPoolBuilder {
    fn new() -> Self {
        Self {
            counts: HashMap::new(),
        }
    }

    fn record(&mut self, s: &str) -> u32 {
        *self.counts.entry(s.to_owned()).or_insert(0) += 1;
        0
    }

    /// Assign IDs ordered by descending frequency so the 128 most common
    /// strings encode as 1-byte varints.
    fn finish(self) -> (HashMap<String, u32>, String, Vec<u8>) {
        let mut entries: Vec<(String, usize)> = self.counts.into_iter().collect();
        entries.sort_by(|(a, ca), (b, cb)| Reverse(*cb).cmp(&Reverse(*ca)).then_with(|| a.cmp(b)));
        let mut ids = HashMap::with_capacity(entries.len());
        let mut pool = String::new();
        let mut offsets = Vec::with_capacity((entries.len() + 1) * 4);
        for (idx, (s, _)) in entries.into_iter().enumerate() {
            offsets.extend_from_slice(&(pool.len() as u32).to_le_bytes());
            pool.push_str(&s);
            ids.insert(s, idx as u32);
        }
        offsets.extend_from_slice(&(pool.len() as u32).to_le_bytes());
        (ids, pool, offsets)
    }
}

fn push_u32_slice(out: &mut Vec<u8>, ids: &HashMap<String, u32>, items: &[String]) -> (u32, u32) {
    let start = (out.len() / 4) as u32;
    for item in items {
        let id = ids[item.as_str()];
        out.extend_from_slice(&id.to_le_bytes());
    }
    let end = (out.len() / 4) as u32;
    (start, end)
}

fn build_open_hash_table(
    entries: &[(String, u32)],
    ids: &HashMap<String, u32>,
) -> (usize, Vec<u8>) {
    let min_slots = (entries.len().saturating_mul(3) / 2 + 1).max(8);
    let slots = min_slots.next_power_of_two();
    let mask = slots - 1;
    let mut table = vec![(u32::MAX, 0u32); slots];
    for (name, val) in entries {
        let str_id = ids[name.as_str()];
        let mut slot = (fx_hash_bytes_le(name.as_bytes()) as usize) & mask;
        while table[slot].0 != u32::MAX {
            slot = (slot + 1) & mask;
        }
        table[slot] = (str_id, *val);
    }
    let mut bytes = Vec::with_capacity(slots * 8);
    for (str_id, val) in table {
        bytes.extend_from_slice(&str_id.to_le_bytes());
        bytes.extend_from_slice(&val.to_le_bytes());
    }
    (slots, bytes)
}

fn format_opt_str(s: Option<&str>) -> String {
    match s {
        None => "None".to_string(),
        Some(v) => format!("Some({v:?})"),
    }
}

fn format_opt_tier(t: Option<ProvenanceTier>) -> String {
    match t {
        None => "None".to_string(),
        Some(ProvenanceTier::Authored) => "Some(ProvenanceTier::Authored)".to_string(),
        Some(ProvenanceTier::FormalsAudited) => "Some(ProvenanceTier::FormalsAudited)".to_string(),
        Some(ProvenanceTier::Audited) => "Some(ProvenanceTier::Audited)".to_string(),
    }
}

fn format_str_slice(items: &[String]) -> String {
    let mut s = String::from("&[");
    for item in items {
        s.push_str(&format!("{item:?}, "));
    }
    s.push(']');
    s
}

struct EncodedStubMeta {
    fn_range: (u32, u32),
    ds_range: (u32, u32),
    s3_range: (u32, u32),
    ambient_range: (u32, u32),
    ambient_fn_range: (u32, u32),
    s3_generics_range: (u32, u32),
    s3_denylist_range: (u32, u32),
}

fn format_stub_spec(stub: &ParsedStub, meta: &EncodedStubMeta) -> String {
    format!(
        "StubSpec::new({name:?}, {schema_version}, {package}, {version:?}, {partial}, {provenance}, {exports_complete}, {attaches}, StubFlags {{ injects: {injects}, s3_methods: {s3_methods}, network_call: {network_call}, format_template: {format_template}, schema_semantics: {schema_semantics}, attaches: {attaches_flag}, datasets: {datasets} }}, ({fn_s}, {fn_e}), ({ds_s}, {ds_e}), ({s3_s}, {s3_e}), ({amb_s}, {amb_e}), ({ambf_s}, {ambf_e}), ({s3g_s}, {s3g_e}), ({s3d_s}, {s3d_e}))",
        name = stub.stem,
        schema_version = format_opt_str(stub.raw.schema_version.as_deref()),
        package = format_opt_str(stub.raw.package.as_deref()),
        version = stub.raw.version,
        partial = stub.raw.partial,
        provenance = format_opt_tier(stub.raw.provenance),
        exports_complete = stub.raw.exports_complete,
        attaches = format_str_slice(&stub.raw.attaches),
        injects = stub.flags.injects,
        s3_methods = stub.flags.s3_methods,
        network_call = stub.flags.network_call,
        format_template = stub.flags.format_template,
        schema_semantics = stub.flags.schema_semantics,
        attaches_flag = stub.flags.attaches,
        datasets = stub.flags.datasets,
        fn_s = meta.fn_range.0,
        fn_e = meta.fn_range.1,
        ds_s = meta.ds_range.0,
        ds_e = meta.ds_range.1,
        s3_s = meta.s3_range.0,
        s3_e = meta.s3_range.1,
        amb_s = meta.ambient_range.0,
        amb_e = meta.ambient_range.1,
        ambf_s = meta.ambient_fn_range.0,
        ambf_e = meta.ambient_fn_range.1,
        s3g_s = meta.s3_generics_range.0,
        s3g_e = meta.s3_generics_range.1,
        s3d_s = meta.s3_denylist_range.0,
        s3d_e = meta.s3_denylist_range.1,
    )
}

fn emit_filtered_slice(
    out: &mut String,
    const_name: &str,
    packages: &[&ParsedStub],
    pred: impl Fn(&StubFlags) -> bool,
) {
    out.push_str(&format!("pub(crate) static {const_name}: &[&str] = &[\n"));
    for stub in packages {
        if pred(&stub.flags) {
            out.push_str(&format!("    {:?},\n", stub.stem));
        }
    }
    out.push_str("];\n");
}

fn main() {
    println!("cargo:rerun-if-changed=upstream-versions.json");
    println!("cargo:rerun-if-changed=src/schema.rs");
    println!("cargo:rerun-if-changed=src/codec.rs");

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let mut paths = Vec::new();
    stub_paths(Path::new("vendor"), &mut paths);

    // Parse upstream-versions.json at build time.
    let upstream_raw =
        fs::read_to_string("upstream-versions.json").expect("read upstream-versions.json");
    let upstream_versions: BTreeMap<String, String> =
        serde_json::from_str(&upstream_raw).expect("parse upstream-versions.json");

    // Parse every vendored JSON stub via serde_json (exact normative schema).
    let mut parsed_map: BTreeMap<String, ParsedStub> = BTreeMap::new();
    let mut eval_functions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut captures_promise_functions: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for path in paths {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("UTF-8 stub name")
            .to_owned();
        let json =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let raw: RawFile =
            serde_json::from_str(&json).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
        if let Some(sv) = raw.schema_version.as_deref() {
            assert!(
                matches!(sv, "1" | "2"),
                "unsupported schema_version `{sv}` in {}",
                path.display()
            );
        }
        let mut s3_methods = BTreeMap::new();
        for m in &raw.s3_methods {
            assert!(
                s3_methods
                    .insert((m.generic.clone(), m.class.clone()), m.signature.clone())
                    .is_none(),
                "duplicate S3 method `{}.{}` in {}",
                m.generic,
                m.class,
                path.display()
            );
        }
        let flags = StubFlags {
            injects: raw.functions.0.values().any(|s| !s.injects.is_empty()),
            s3_methods: !s3_methods.is_empty(),
            network_call: raw.functions.0.values().any(|s| s.network_call),
            format_template: raw
                .functions
                .0
                .values()
                .any(|s| s.format_template.is_some()),
            schema_semantics: raw
                .functions
                .0
                .values()
                .any(FunctionSig::has_schema_semantics),
            attaches: !raw.attaches.is_empty(),
            datasets: !raw.datasets.is_empty(),
        };
        for (fn_name, sig) in &raw.functions.0 {
            if !sig.eval.is_empty() && stem != "base" {
                eval_functions
                    .entry(fn_name.clone())
                    .or_default()
                    .push(stem.clone());
            }
            if sig
                .eval
                .values()
                .any(|mode| *mode == EvalMode::CapturesPromise)
            {
                captures_promise_functions
                    .entry(fn_name.clone())
                    .or_default()
                    .push(stem.clone());
            }
        }
        assert!(
            parsed_map
                .insert(
                    stem.clone(),
                    ParsedStub {
                        stem,
                        raw,
                        s3_methods,
                        flags,
                    },
                )
                .is_none(),
            "duplicate vendored stub"
        );
    }

    let base_stub = parsed_map
        .remove("base")
        .expect("missing vendored stub: base");
    let pkg_stubs: Vec<ParsedStub> = parsed_map.into_values().collect();
    let all_stubs: Vec<&ParsedStub> = std::iter::once(&base_stub)
        .chain(pkg_stubs.iter())
        .collect();

    // Pass 1: count string frequencies across all stubs to build a compact
    // shared string pool where the 128 hottest strings get 1-byte varint IDs.
    let mut pool_builder = StringPoolBuilder::new();
    let mut scratch = Vec::new();
    for stub in &all_stubs {
        for (name, sig) in &stub.raw.functions.0 {
            pool_builder.record(name);
            scratch.clear();
            let mut enc = Encoder {
                out: &mut scratch,
                intern: |s: &str| pool_builder.record(s),
            };
            enc.encode_sig(sig);
        }
        for (name, rt) in &stub.raw.datasets {
            pool_builder.record(name);
            scratch.clear();
            let mut enc = Encoder {
                out: &mut scratch,
                intern: |s: &str| pool_builder.record(s),
            };
            enc.encode_rtype(rt);
        }
        for ((generic, class), sig) in &stub.s3_methods {
            pool_builder.record(generic);
            pool_builder.record(class);
            scratch.clear();
            let mut enc = Encoder {
                out: &mut scratch,
                intern: |s: &str| pool_builder.record(s),
            };
            enc.encode_sig(sig);
        }
        for s in &stub.raw.globals.ambient {
            pool_builder.record(s);
        }
        for s in &stub.raw.globals.ambient_functions {
            pool_builder.record(s);
        }
        for s in &stub.raw.globals.s3_generics {
            pool_builder.record(s);
        }
        for s in &stub.raw.globals.s3_split_denylist {
            pool_builder.record(s);
        }
        for inv in stub.raw.standard_packages.values() {
            for s in inv
                .exports
                .iter()
                .chain(inv.lazydata.iter())
                .chain(inv.internals.iter())
            {
                pool_builder.record(s);
            }
        }
    }
    let (str_ids, str_pool, str_offsets) = pool_builder.finish();

    // Pass 2: encode all stubs into contiguous binary blobs.
    let mut stubs_data = Vec::new();
    let mut fn_index = Vec::new();
    let mut ds_index = Vec::new();
    let mut s3_index = Vec::new();
    let mut globals_ids = Vec::new();

    let mut metas = Vec::with_capacity(all_stubs.len());
    let mut base_fn_entries: Vec<(String, u32)> = Vec::new();
    let mut base_ds_entries: Vec<(String, u32)> = Vec::new();

    for (stub_idx, stub) in all_stubs.iter().enumerate() {
        let fn_start = (fn_index.len() / 8) as u32;
        for (name, sig) in &stub.raw.functions.0 {
            let global_fn_idx = (fn_index.len() / 8) as u32;
            if stub_idx == 0 {
                base_fn_entries.push((name.clone(), global_fn_idx));
            }
            let data_off = stubs_data.len() as u32;
            let mut enc = Encoder {
                out: &mut stubs_data,
                intern: |s: &str| str_ids[s],
            };
            enc.encode_sig(sig);
            let name_id = str_ids[name.as_str()];
            fn_index.extend_from_slice(&name_id.to_le_bytes());
            fn_index.extend_from_slice(&data_off.to_le_bytes());
        }
        let fn_end = (fn_index.len() / 8) as u32;

        let ds_start = (ds_index.len() / 8) as u32;
        for (name, rt) in &stub.raw.datasets {
            let global_ds_idx = (ds_index.len() / 8) as u32;
            if stub_idx == 0 {
                base_ds_entries.push((name.clone(), global_ds_idx));
            }
            let data_off = stubs_data.len() as u32;
            let mut enc = Encoder {
                out: &mut stubs_data,
                intern: |s: &str| str_ids[s],
            };
            enc.encode_rtype(rt);
            let name_id = str_ids[name.as_str()];
            ds_index.extend_from_slice(&name_id.to_le_bytes());
            ds_index.extend_from_slice(&data_off.to_le_bytes());
        }
        let ds_end = (ds_index.len() / 8) as u32;

        let s3_start = (s3_index.len() / 12) as u32;
        for ((generic, class), sig) in &stub.s3_methods {
            let data_off = stubs_data.len() as u32;
            let mut enc = Encoder {
                out: &mut stubs_data,
                intern: |s: &str| str_ids[s],
            };
            enc.encode_sig(sig);
            let g_id = str_ids[generic.as_str()];
            let c_id = str_ids[class.as_str()];
            s3_index.extend_from_slice(&g_id.to_le_bytes());
            s3_index.extend_from_slice(&c_id.to_le_bytes());
            s3_index.extend_from_slice(&data_off.to_le_bytes());
        }
        let s3_end = (s3_index.len() / 12) as u32;

        let ambient_range = push_u32_slice(&mut globals_ids, &str_ids, &stub.raw.globals.ambient);
        let ambient_fn_range = push_u32_slice(
            &mut globals_ids,
            &str_ids,
            &stub.raw.globals.ambient_functions,
        );
        let s3_generics_range =
            push_u32_slice(&mut globals_ids, &str_ids, &stub.raw.globals.s3_generics);
        let s3_denylist_range = push_u32_slice(
            &mut globals_ids,
            &str_ids,
            &stub.raw.globals.s3_split_denylist,
        );

        metas.push(EncodedStubMeta {
            fn_range: (fn_start, fn_end),
            ds_range: (ds_start, ds_end),
            s3_range: (s3_start, s3_end),
            ambient_range,
            ambient_fn_range,
            s3_generics_range,
            s3_denylist_range,
        });
    }

    // Build standard-package ID lists and unified base symbol FxHash table.
    let mut std_pkg_ids = Vec::new();
    let mut std_ranges = [((0u32, 0u32), (0u32, 0u32), (0u32, 0u32)); 7];
    let mut base_sym_flags: BTreeMap<String, u32> = BTreeMap::new();

    for (idx, pkg) in STANDARD_PACKAGES.iter().enumerate() {
        let bit = 1u32 << idx;
        if let Some(inv) = base_stub.raw.standard_packages.get(*pkg) {
            let exp_start = (std_pkg_ids.len() / 4) as u32;
            for sym in &inv.exports {
                *base_sym_flags.entry(sym.clone()).or_default() |= bit;
                std_pkg_ids.extend_from_slice(&str_ids[sym.as_str()].to_le_bytes());
            }
            let exp_end = (std_pkg_ids.len() / 4) as u32;

            let lazy_start = (std_pkg_ids.len() / 4) as u32;
            for sym in &inv.lazydata {
                *base_sym_flags.entry(sym.clone()).or_default() |= bit << 7;
                std_pkg_ids.extend_from_slice(&str_ids[sym.as_str()].to_le_bytes());
            }
            let lazy_end = (std_pkg_ids.len() / 4) as u32;

            let int_start = (std_pkg_ids.len() / 4) as u32;
            for sym in &inv.internals {
                *base_sym_flags.entry(sym.clone()).or_default() |= bit << 14;
                std_pkg_ids.extend_from_slice(&str_ids[sym.as_str()].to_le_bytes());
            }
            let int_end = (std_pkg_ids.len() / 4) as u32;

            std_ranges[idx] = (
                (exp_start, exp_end),
                (lazy_start, lazy_end),
                (int_start, int_end),
            );
        }
    }
    for s in &base_stub.raw.globals.ambient {
        *base_sym_flags.entry(s.clone()).or_default() |= BASE_FLAG_AMBIENT;
    }
    for s in &base_stub.raw.globals.ambient_functions {
        *base_sym_flags.entry(s.clone()).or_default() |= BASE_FLAG_AMBIENT_FUNCTION;
    }
    for s in &base_stub.raw.globals.s3_generics {
        *base_sym_flags.entry(s.clone()).or_default() |= BASE_FLAG_S3_GENERIC;
    }
    for s in &base_stub.raw.globals.s3_split_denylist {
        *base_sym_flags.entry(s.clone()).or_default() |= BASE_FLAG_S3_SPLIT_DENYLIST;
    }
    for (name, sig) in &base_stub.raw.functions.0 {
        let entry = base_sym_flags.entry(name.clone()).or_default();
        *entry |= BASE_FLAG_HAS_FUNCTION;
        if sig.has_schema_semantics() {
            *entry |= BASE_FLAG_SCHEMA_SEMANTICS_FN;
        }
    }
    for name in base_stub.raw.datasets.keys() {
        *base_sym_flags.entry(name.clone()).or_default() |= BASE_FLAG_HAS_DATASET;
    }

    let base_sym_entries: Vec<(String, u32)> = base_sym_flags.into_iter().collect();
    let (base_symtab_slots, base_symtab_bytes) = build_open_hash_table(&base_sym_entries, &str_ids);
    let (base_fn_table_slots, base_fn_table_bytes) =
        build_open_hash_table(&base_fn_entries, &str_ids);
    let (base_ds_table_slots, base_ds_table_bytes) =
        build_open_hash_table(&base_ds_entries, &str_ids);

    // Clean stale .json.deflate files from earlier builds in OUT_DIR.
    for entry in fs::read_dir(&out_dir).expect("read OUT_DIR") {
        let path = entry.expect("read OUT_DIR entry").path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".json.deflate"))
        {
            fs::remove_file(path).expect("remove stale deflate blob");
        }
    }

    // Write binary blobs to OUT_DIR.
    fs::write(out_dir.join("strings.txt"), str_pool.as_bytes()).expect("write strings.txt");
    fs::write(out_dir.join("str_offsets.bin"), &str_offsets).expect("write str_offsets.bin");
    fs::write(out_dir.join("stubs_data.bin"), &stubs_data).expect("write stubs_data.bin");
    fs::write(out_dir.join("fn_index.bin"), &fn_index).expect("write fn_index.bin");
    fs::write(out_dir.join("ds_index.bin"), &ds_index).expect("write ds_index.bin");
    fs::write(out_dir.join("s3_index.bin"), &s3_index).expect("write s3_index.bin");
    fs::write(out_dir.join("globals_ids.bin"), &globals_ids).expect("write globals_ids.bin");
    fs::write(out_dir.join("std_pkg_ids.bin"), &std_pkg_ids).expect("write std_pkg_ids.bin");
    fs::write(out_dir.join("base_symtab.bin"), &base_symtab_bytes).expect("write base_symtab.bin");
    fs::write(out_dir.join("base_fn_table.bin"), &base_fn_table_bytes)
        .expect("write base_fn_table.bin");
    fs::write(out_dir.join("base_ds_table.bin"), &base_ds_table_bytes)
        .expect("write base_ds_table.bin");

    // Emit packages.rs glue.
    let mut out = String::new();
    out.push_str(&format!(
        "pub(crate) const BASE_SYMTAB_SLOTS: usize = {base_symtab_slots};\n"
    ));
    out.push_str(&format!(
        "pub(crate) const BASE_FN_TABLE_SLOTS: usize = {base_fn_table_slots};\n"
    ));
    out.push_str(&format!(
        "pub(crate) const BASE_DS_TABLE_SLOTS: usize = {base_ds_table_slots};\n"
    ));
    out.push_str(&format!(
        "pub(crate) const BASE_HAS_NETWORK_CALL: bool = {};\n",
        base_stub.flags.network_call
    ));
    out.push_str(&format!(
        "pub(crate) const BASE_HAS_FORMAT_TEMPLATE: bool = {};\n",
        base_stub.flags.format_template
    ));
    out.push_str(&format!(
        "pub(crate) static BASE_S3_GENERICS: &[&str] = {};\n",
        format_str_slice(&base_stub.raw.globals.s3_generics)
    ));
    out.push_str(&format!(
        "pub(crate) static BASE_S3_SPLIT_DENYLIST: &[&str] = {};\n",
        format_str_slice(&base_stub.raw.globals.s3_split_denylist)
    ));
    out.push_str("pub(crate) static BASE_STD_RANGES: [StdPkgRanges; 7] = [\n");
    for ((es, ee), (ls, le), (is, ie)) in std_ranges {
        out.push_str(&format!(
            "    (({es}, {ee}), ({ls}, {le}), ({is}, {ie})),\n"
        ));
    }
    out.push_str("];\n");

    out.push_str(&format!(
        "pub(crate) static BASE_SPEC: StubSpec = {};\n",
        format_stub_spec(&base_stub, &metas[0])
    ));

    out.push_str(&format!(
        "pub(crate) static PACKAGE_SPECS: [StubSpec; {}] = [\n",
        pkg_stubs.len()
    ));
    for (stub, meta) in pkg_stubs.iter().zip(metas.iter().skip(1)) {
        out.push_str("    ");
        out.push_str(&format_stub_spec(stub, meta));
        out.push_str(",\n");
    }
    out.push_str("];\n");

    let pkg_refs: Vec<&ParsedStub> = pkg_stubs.iter().collect();
    emit_filtered_slice(&mut out, "PACKAGES_WITH_INJECTS", &pkg_refs, |f| f.injects);
    emit_filtered_slice(&mut out, "PACKAGES_WITH_S3_METHODS", &pkg_refs, |f| {
        f.s3_methods
    });

    out.push_str("pub(crate) static AUDITED_VERSIONS: &[(&str, &str)] = &[\n");
    for (pkg, ver) in &upstream_versions {
        out.push_str(&format!("    ({pkg:?}, {ver:?}),\n"));
    }
    out.push_str("];\n");

    out.push_str("pub(crate) static EMBEDDED_EVAL_FUNCTIONS: &[(&str, &[&str])] = &[\n");
    for (fn_name, mut pkgs) in eval_functions {
        pkgs.sort();
        pkgs.dedup();
        out.push_str(&format!("    ({fn_name:?}, &["));
        for pkg in pkgs {
            out.push_str(&format!("{pkg:?}, "));
        }
        out.push_str("]),\n");
    }
    out.push_str("];\n");

    out.push_str(
        "pub(crate) static EMBEDDED_CAPTURES_PROMISE_FUNCTIONS: &[(&str, &[&str])] = &[\n",
    );
    for (fn_name, mut pkgs) in captures_promise_functions {
        pkgs.sort();
        pkgs.dedup();
        out.push_str(&format!("    ({fn_name:?}, &["));
        for pkg in pkgs {
            out.push_str(&format!("{pkg:?}, "));
        }
        out.push_str("]),\n");
    }
    out.push_str("];\n");

    fs::write(out_dir.join("packages.rs"), out).expect("write packages.rs");
}
