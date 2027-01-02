//! Lossless compact binary codec for embedded typeshed entries, shared between
//! `build.rs` (encoding) and runtime (`src/compiled.rs` decoding). Zero unsafe
//! code; all strings live in one compile-time-validated `&'static str` pool.

use std::collections::BTreeMap;

use crate::schema::{
    AssertionProvenance, AssertionProvenanceKind, AssertionSpec, AtomicMode, CallbackArg,
    ClaimProvenance, CollapseLengthControl, ConditionalScopeEffect, CurrentScopeWhen,
    DefaultCurrentScope, DegradedMark, EvalMode, ForceSpec, FormatTemplateKind, FunctionProvenance,
    FunctionSig, HigherOrderResult, HigherOrderResultKind, HigherOrderSpec, InjectSpec,
    InjectionMode, InputModeOutcome, JsonClassOpenness, JsonRType, ParamSpec, PredicateSpec,
    ProvenanceTier, RecycleZeroLengthControl, RecycledValuesLengthSpec, ReturnLengthSpec,
    ReturnModeSpec, ReturnSlot, ReturnSpec, SchemaEffect, ScopeEffect,
};

/// Deterministic little-endian FxHash for compile-time static open-addressed
/// hash tables built in `build.rs` and probed at runtime.
#[inline]
pub(crate) const fn fx_hash_bytes_le(mut bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h: u64 = 0;
    while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
        h = (h.rotate_left(5) ^ u64::from_le_bytes(*chunk)).wrapping_mul(K);
        bytes = rest;
    }
    if let Some((chunk, rest)) = bytes.split_first_chunk::<4>() {
        h = (h.rotate_left(5) ^ u32::from_le_bytes(*chunk) as u64).wrapping_mul(K);
        bytes = rest;
    }
    if let Some((chunk, rest)) = bytes.split_first_chunk::<2>() {
        h = (h.rotate_left(5) ^ u16::from_le_bytes(*chunk) as u64).wrapping_mul(K);
        bytes = rest;
    }
    if let Some(&byte) = bytes.first() {
        h = (h.rotate_left(5) ^ byte as u64).wrapping_mul(K);
    }
    h
}

/// Bit flags in the unified base symbol table (`base_symtab.bin`).
/// Bits 0..7 = std exports, 7..14 = std lazydata, 14..21 = std internals.
pub(crate) const BASE_FLAG_AMBIENT: u32 = 1 << 21;
pub(crate) const BASE_FLAG_AMBIENT_FUNCTION: u32 = 1 << 22;
pub(crate) const BASE_FLAG_S3_GENERIC: u32 = 1 << 23;
pub(crate) const BASE_FLAG_S3_SPLIT_DENYLIST: u32 = 1 << 24;
pub(crate) const BASE_FLAG_SCHEMA_SEMANTICS_FN: u32 = 1 << 25;
pub(crate) const BASE_FLAG_HAS_FUNCTION: u32 = 1 << 26;
pub(crate) const BASE_FLAG_HAS_DATASET: u32 = 1 << 27;

// FunctionSig header flag bits.
const SIG_NO_RETURN: u32 = 1 << 0;
const SIG_NETWORK_CALL: u32 = 1 << 1;
const SIG_RETURN_CONCRETE: u32 = 1 << 2;
const SIG_HAS_ALIASES: u32 = 1 << 3;
const SIG_HAS_EVAL: u32 = 1 << 4;
const SIG_HAS_FORCE: u32 = 1 << 5;
const SIG_HAS_INJECTION: u32 = 1 << 6;
const SIG_HAS_FORMAT_TEMPLATE: u32 = 1 << 7;
const SIG_HAS_DATA_MASK_SOURCE: u32 = 1 << 8;
const SIG_HAS_SCHEMA_EFFECT: u32 = 1 << 9;
const SIG_HAS_SCOPE_EFFECT: u32 = 1 << 10;
const SIG_HAS_CONDITIONAL_SCOPE_EFFECT: u32 = 1 << 11;
const SIG_HAS_PREDICATE: u32 = 1 << 12;
const SIG_HAS_ASSERTION: u32 = 1 << 13;
const SIG_HAS_RETURN_LENGTH: u32 = 1 << 14;
const SIG_HAS_RETURN_MODE: u32 = 1 << 15;
const SIG_HAS_HIGHER_ORDER: u32 = 1 << 16;
const SIG_HAS_INJECTS: u32 = 1 << 17;
const SIG_HAS_COMPLETE_PARAMS: u32 = 1 << 18;
const SIG_HAS_SOURCE_RELATIVE_PATH_ARG: u32 = 1 << 19;
const SIG_HAS_PROVENANCE: u32 = 1 << 20;

// ---- Encoder (used by build.rs) ----

#[allow(dead_code)]
pub(crate) struct Encoder<'a, F> {
    pub(crate) out: &'a mut Vec<u8>,
    pub(crate) intern: F,
}

#[allow(dead_code)]
impl<F: FnMut(&str) -> u32> Encoder<'_, F> {
    fn write_u8(&mut self, v: u8) {
        self.out.push(v);
    }

    fn write_varint(&mut self, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.out.push(byte);
                break;
            }
            self.out.push(byte | 0x80);
        }
    }

    fn write_usize(&mut self, v: usize) {
        self.write_varint(v as u64);
    }

    fn write_str(&mut self, s: &str) {
        let id = (self.intern)(s);
        self.write_varint(u64::from(id));
    }

    fn write_opt_str(&mut self, s: Option<&str>) {
        match s {
            None => self.write_u8(0),
            Some(s) => {
                self.write_u8(1);
                self.write_str(s);
            }
        }
    }

    fn write_str_vec(&mut self, items: &[String]) {
        self.write_usize(items.len());
        for s in items {
            self.write_str(s);
        }
    }

    fn write_opt_usize(&mut self, v: Option<usize>) {
        match v {
            None => self.write_u8(0),
            Some(n) => {
                self.write_u8(1);
                self.write_usize(n);
            }
        }
    }

    fn write_opt_bool(&mut self, v: Option<bool>) {
        self.write_u8(match v {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        });
    }

    pub(crate) fn encode_rtype(&mut self, rt: &JsonRType) {
        let mut flags = match rt.na {
            None => 0u8,
            Some(false) => 1u8,
            Some(true) => 2u8,
        };
        if !rt.class.is_empty() {
            flags |= 1 << 2;
        }
        if rt.class_openness.is_some() {
            flags |= 1 << 3;
        }
        if !rt.enum_values.is_empty() {
            flags |= 1 << 4;
        }
        if !rt.columns.is_empty() {
            flags |= 1 << 5;
        }
        if rt.note.is_some() {
            flags |= 1 << 6;
        }
        if !rt.members.is_empty() {
            flags |= 1 << 7;
        }
        self.write_u8(flags);
        self.write_str(&rt.mode);
        self.write_str(&rt.length);
        if !rt.class.is_empty() {
            self.write_str_vec(&rt.class);
        }
        if let Some(openness) = rt.class_openness {
            self.write_u8(match openness {
                JsonClassOpenness::Exact => 0,
                JsonClassOpenness::Prefix => 1,
                JsonClassOpenness::Contains => 2,
            });
        }
        if !rt.enum_values.is_empty() {
            self.write_str_vec(&rt.enum_values);
        }
        if !rt.columns.is_empty() {
            self.write_usize(rt.columns.len());
            for (k, v) in &rt.columns {
                self.write_str(k);
                self.encode_rtype(v);
            }
        }
        if let Some(note) = &rt.note {
            self.write_str(note);
        }
        if !rt.members.is_empty() {
            self.write_str_vec(&rt.members);
        }
    }

    fn encode_param(&mut self, p: &ParamSpec) {
        let name_id = (self.intern)(&p.name);
        let mut pflags = 0u8;
        if p.required {
            pflags |= 1 << 0;
        }
        if p.type_.is_some() {
            pflags |= 1 << 1;
        }
        pflags |= match p.default {
            None => 0,
            Some(false) => 1 << 2,
            Some(true) => 2 << 2,
        };
        if pflags == 0 {
            self.write_varint(u64::from(name_id) << 1);
        } else {
            self.write_varint((u64::from(name_id) << 1) | 1);
            self.write_u8(pflags);
            if let Some(ty) = &p.type_ {
                self.encode_rtype(ty);
            }
        }
    }

    fn encode_atomic_mode(&mut self, m: AtomicMode) {
        self.write_u8(match m {
            AtomicMode::Logical => 0,
            AtomicMode::Integer => 1,
            AtomicMode::Double => 2,
            AtomicMode::Complex => 3,
            AtomicMode::Character => 4,
        });
    }

    fn encode_provenance_tier(&mut self, t: ProvenanceTier) {
        self.write_u8(match t {
            ProvenanceTier::Authored => 0,
            ProvenanceTier::FormalsAudited => 1,
            ProvenanceTier::Audited => 2,
        });
    }

    fn encode_opt_provenance_tier(&mut self, t: Option<ProvenanceTier>) {
        match t {
            None => self.write_u8(0),
            Some(ProvenanceTier::Authored) => self.write_u8(1),
            Some(ProvenanceTier::FormalsAudited) => self.write_u8(2),
            Some(ProvenanceTier::Audited) => self.write_u8(3),
        }
    }

    pub(crate) fn encode_sig(&mut self, sig: &FunctionSig) {
        let mut flags = 0u32;
        if sig.no_return {
            flags |= SIG_NO_RETURN;
        }
        if sig.network_call {
            flags |= SIG_NETWORK_CALL;
        }
        if matches!(sig.return_, ReturnSpec::Concrete(_)) {
            flags |= SIG_RETURN_CONCRETE;
        }
        if !sig.aliases.is_empty() {
            flags |= SIG_HAS_ALIASES;
        }
        if !sig.eval.is_empty() {
            flags |= SIG_HAS_EVAL;
        }
        if sig.force.is_some() {
            flags |= SIG_HAS_FORCE;
        }
        if !sig.injection.is_empty() {
            flags |= SIG_HAS_INJECTION;
        }
        if sig.format_template.is_some() {
            flags |= SIG_HAS_FORMAT_TEMPLATE;
        }
        if sig.data_mask_source.is_some() {
            flags |= SIG_HAS_DATA_MASK_SOURCE;
        }
        if sig.schema_effect.is_some() {
            flags |= SIG_HAS_SCHEMA_EFFECT;
        }
        if sig.scope_effect.is_some() {
            flags |= SIG_HAS_SCOPE_EFFECT;
        }
        if sig.conditional_scope_effect.is_some() {
            flags |= SIG_HAS_CONDITIONAL_SCOPE_EFFECT;
        }
        if sig.predicate.is_some() {
            flags |= SIG_HAS_PREDICATE;
        }
        if sig.assertion.is_some() {
            flags |= SIG_HAS_ASSERTION;
        }
        if sig.return_length.is_some() {
            flags |= SIG_HAS_RETURN_LENGTH;
        }
        if sig.return_mode.is_some() {
            flags |= SIG_HAS_RETURN_MODE;
        }
        if sig.higher_order.is_some() {
            flags |= SIG_HAS_HIGHER_ORDER;
        }
        if !sig.injects.is_empty() {
            flags |= SIG_HAS_INJECTS;
        }
        if sig.complete_params.is_some() {
            flags |= SIG_HAS_COMPLETE_PARAMS;
        }
        if sig.source_relative_path_arg.is_some() {
            flags |= SIG_HAS_SOURCE_RELATIVE_PATH_ARG;
        }
        if sig.provenance.is_some() {
            flags |= SIG_HAS_PROVENANCE;
        }

        self.write_varint(u64::from(flags));
        self.write_usize(sig.params.len());
        for p in &sig.params {
            self.encode_param(p);
        }
        match &sig.return_ {
            ReturnSpec::Slot(slot) => self.write_u8(match slot {
                ReturnSlot::Arg0 => 0,
                ReturnSlot::ConcatOfArgs => 1,
            }),
            ReturnSpec::Concrete(rt) => self.encode_rtype(rt),
        }
        if !sig.aliases.is_empty() {
            self.write_str_vec(&sig.aliases);
        }
        if !sig.eval.is_empty() {
            self.write_usize(sig.eval.len());
            for (k, v) in &sig.eval {
                self.write_str(k);
                self.write_u8(match v {
                    EvalMode::Normal => 0,
                    EvalMode::QuotedSymbol => 1,
                    EvalMode::QuotedExpression => 2,
                    EvalMode::CapturesPromise => 3,
                    EvalMode::DataMask => 4,
                    EvalMode::TidySelect => 5,
                });
            }
        }
        if let Some(ForceSpec::SoleArgument { param, allow_named }) = &sig.force {
            self.write_str(param);
            self.write_u8(u8::from(*allow_named));
        }
        if !sig.injection.is_empty() {
            self.write_usize(sig.injection.len());
            for (k, v) in &sig.injection {
                self.write_str(k);
                self.write_u8(match v {
                    InjectionMode::Splice => 0,
                    InjectionMode::Full => 1,
                });
            }
        }
        if let Some(ft) = sig.format_template {
            self.write_u8(match ft {
                FormatTemplateKind::CliMessage => 0,
                FormatTemplateKind::CliVariadicText => 1,
            });
        }
        if let Some(dms) = &sig.data_mask_source {
            self.write_str(dms);
        }
        if let Some(se) = sig.schema_effect {
            self.write_u8(match se {
                SchemaEffect::Preserve => 0,
                SchemaEffect::AddNamedArgs => 1,
                SchemaEffect::GroupBy => 2,
                SchemaEffect::Transmute => 3,
                SchemaEffect::Rename => 4,
                SchemaEffect::Relocate => 5,
                SchemaEffect::Select => 6,
                SchemaEffect::Aggregate => 7,
                SchemaEffect::ExpressionValue => 8,
                SchemaEffect::Join => 9,
                SchemaEffect::Pivot => 10,
            });
        }
        if let Some(ScopeEffect::UnknownBindings) = sig.scope_effect {
            self.write_u8(0);
        }
        if let Some(cse) = &sig.conditional_scope_effect {
            match cse.effect {
                ScopeEffect::UnknownBindings => self.write_u8(0),
            }
            self.write_str(&cse.current_scope_when.param);
            self.write_u8(u8::from(cse.current_scope_when.equals));
            match cse.default_current_scope {
                DefaultCurrentScope::TopLevel => self.write_u8(0),
            }
        }
        if let Some(pred) = &sig.predicate {
            self.write_str(&pred.subject_param);
            self.encode_rtype(&pred.target);
        }
        if let Some(a) = &sig.assertion {
            self.write_str(&a.subject_param);
            self.encode_rtype(&a.target);
            self.write_opt_str(a.allow_null_param.as_deref());
            self.write_opt_str(a.allow_na_param.as_deref());
            self.write_opt_str(a.collect_param.as_deref());
            self.write_opt_str(a.length_param.as_deref());
            self.write_opt_str(a.allow_missing_param.as_deref());
            self.write_opt_str(a.ptype_param.as_deref());
            self.write_opt_str(a.choices_param.as_deref());
            self.write_u8(match a.provenance.kind {
                AssertionProvenanceKind::StandaloneTypesCheck => 0,
                AssertionProvenanceKind::CheckmateAssert => 1,
                AssertionProvenanceKind::VctrsAssert => 2,
            });
            self.write_str_vec(&a.provenance.fingerprint_params);
        }
        if let Some(rl) = &sig.return_length {
            match rl {
                ReturnLengthSpec::ParamValue {
                    param,
                    default_length,
                } => {
                    self.write_u8(0);
                    self.write_str(param);
                    self.write_usize(*default_length);
                }
                ReturnLengthSpec::ZeroIfAnyParamZero { params } => {
                    self.write_u8(1);
                    self.write_str_vec(params);
                }
                ReturnLengthSpec::ZeroIfAllParamsZero { params } => {
                    self.write_u8(2);
                    self.write_str_vec(params);
                }
                ReturnLengthSpec::SameEmptiness { param } => {
                    self.write_u8(3);
                    self.write_str(param);
                }
                ReturnLengthSpec::RecycledValues(spec) => {
                    self.write_u8(4);
                    self.write_str_vec(&spec.value_params);
                    self.write_str_vec(&spec.control_params);
                    self.write_opt_str(spec.all_values_zero.as_deref());
                    self.write_opt_str(spec.any_value_zero.as_deref());
                    match &spec.collapse {
                        None => self.write_u8(0),
                        Some(c) => {
                            self.write_u8(1);
                            self.write_str(&c.param);
                            self.write_str(&c.when);
                            self.write_str(&c.length);
                        }
                    }
                    match &spec.recycle0 {
                        None => self.write_u8(0),
                        Some(r) => {
                            self.write_u8(1);
                            self.write_str(&r.param);
                            self.write_str(&r.when);
                            self.write_str(&r.any_value_zero);
                        }
                    }
                }
            }
        }
        if let Some(rm) = &sig.return_mode {
            match rm {
                ReturnModeSpec::TestTemplate { test, values } => {
                    self.write_u8(0);
                    self.write_str(test);
                    self.write_str_vec(values);
                }
                ReturnModeSpec::InputMode {
                    params,
                    modes,
                    empty,
                    drop_controls,
                } => {
                    self.write_u8(1);
                    self.write_str_vec(params);
                    self.write_usize(modes.len());
                    for (&k, v) in modes {
                        self.encode_atomic_mode(k);
                        match v {
                            InputModeOutcome::Single(m) => {
                                self.write_u8(0);
                                self.encode_atomic_mode(*m);
                            }
                            InputModeOutcome::Multiple(ms) => {
                                self.write_u8(1);
                                self.write_usize(ms.len());
                                for &m in ms {
                                    self.encode_atomic_mode(m);
                                }
                            }
                        }
                    }
                    match empty {
                        None => self.write_u8(0),
                        Some(m) => {
                            self.write_u8(1);
                            self.encode_atomic_mode(*m);
                        }
                    }
                    self.write_str_vec(drop_controls);
                }
            }
        }
        if let Some(ho) = &sig.higher_order {
            self.write_opt_str(ho.callback_return_mode.as_deref());
            self.write_str(&ho.callback_param);
            self.write_usize(ho.callback_position);
            self.write_usize(ho.callback_args.len());
            for arg in &ho.callback_args {
                self.write_u8(match arg {
                    CallbackArg::ElementOfArg0 => 0,
                    CallbackArg::ElementsOfArg0 => 1,
                    CallbackArg::ElementOfArg1 => 2,
                    CallbackArg::Unknown => 3,
                    CallbackArg::AccumulatorAndElement => 4,
                    CallbackArg::ElementsAfterCallback => 5,
                });
            }
            self.write_u8(match ho.result.kind {
                HigherOrderResultKind::ListOfCallbackReturn => 0,
                HigherOrderResultKind::VectorOf => 1,
                HigherOrderResultKind::SameAsArg0 => 2,
                HigherOrderResultKind::CallbackReturn => 3,
                HigherOrderResultKind::FirstArg => 4,
                HigherOrderResultKind::Simplify => 5,
                HigherOrderResultKind::FunValueTemplate => 6,
                HigherOrderResultKind::CallbackIdentity => 7,
            });
            self.write_opt_str(ho.result.mode.as_deref());
            self.write_opt_usize(ho.result.length_arg);
            self.write_opt_usize(ho.result.source_arg);
            self.write_opt_usize(ho.result.template_position);
            let rflags = u8::from(ho.result.unknown_length)
                | (u8::from(ho.result.include_callback_schema) << 1);
            self.write_u8(rflags);
        }
        if !sig.injects.is_empty() {
            self.write_usize(sig.injects.len());
            for inj in &sig.injects {
                self.write_str_vec(&inj.into);
                self.write_str_vec(&inj.strings_from);
                self.write_str_vec(&inj.names);
            }
        }
        if let Some(cp) = sig.complete_params {
            self.write_u8(u8::from(cp));
        }
        if let Some(srp) = sig.source_relative_path_arg {
            self.write_usize(srp);
        }
        if let Some(prov) = &sig.provenance {
            match prov {
                FunctionProvenance::Tier(t) => {
                    self.write_u8(0);
                    self.encode_provenance_tier(*t);
                }
                FunctionProvenance::Claims(c) => {
                    self.write_u8(1);
                    self.encode_opt_provenance_tier(c.return_type);
                    self.encode_opt_provenance_tier(c.params);
                }
            }
        }
    }
}

// ---- Decoder (used at runtime by src/compiled.rs) ----

#[allow(dead_code)]
pub(crate) struct Decoder<'a, F> {
    bytes: &'a [u8],
    pos: usize,
    resolve_str: F,
}

#[allow(dead_code)]
impl<'a, F: Fn(u32) -> &'static str> Decoder<'a, F> {
    #[inline]
    pub(crate) fn new(bytes: &'a [u8], pos: usize, resolve_str: F) -> Self {
        Self {
            bytes,
            pos,
            resolve_str,
        }
    }

    #[inline]
    fn read_u8(&mut self) -> u8 {
        let b = self.bytes[self.pos];
        self.pos += 1;
        b
    }

    #[inline]
    fn read_varint(&mut self) -> u64 {
        let first = self.read_u8();
        if first < 0x80 {
            return u64::from(first);
        }
        let mut out = u64::from(first & 0x7f);
        let mut shift = 7u32;
        loop {
            let b = self.read_u8();
            out |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return out;
            }
            shift += 7;
        }
    }

    #[inline]
    fn read_usize(&mut self) -> usize {
        self.read_varint() as usize
    }

    #[inline]
    fn read_str(&mut self) -> String {
        let id = self.read_varint() as u32;
        (self.resolve_str)(id).to_owned()
    }

    fn read_opt_str(&mut self) -> Option<String> {
        (self.read_u8() != 0).then(|| self.read_str())
    }

    fn read_str_vec(&mut self) -> Vec<String> {
        let len = self.read_usize();
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.read_str());
        }
        out
    }

    fn read_opt_usize(&mut self) -> Option<usize> {
        (self.read_u8() != 0).then(|| self.read_usize())
    }

    pub(crate) fn decode_rtype(&mut self) -> JsonRType {
        let flags = self.read_u8();
        let na = match flags & 0b11 {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            _ => unreachable!(),
        };
        let mode = self.read_str();
        let length = self.read_str();
        if flags < 4 {
            return JsonRType {
                mode,
                length,
                na,
                class: Vec::new(),
                class_openness: None,
                enum_values: Vec::new(),
                columns: BTreeMap::new(),
                note: None,
                members: Vec::new(),
            };
        }
        let class = if (flags & (1 << 2)) != 0 {
            self.read_str_vec()
        } else {
            Vec::new()
        };
        let class_openness = if (flags & (1 << 3)) != 0 {
            Some(match self.read_u8() {
                0 => JsonClassOpenness::Exact,
                1 => JsonClassOpenness::Prefix,
                2 => JsonClassOpenness::Contains,
                _ => unreachable!(),
            })
        } else {
            None
        };
        let enum_values = if (flags & (1 << 4)) != 0 {
            self.read_str_vec()
        } else {
            Vec::new()
        };
        let columns = if (flags & (1 << 5)) != 0 {
            let len = self.read_usize();
            let mut map = BTreeMap::new();
            for _ in 0..len {
                let k = self.read_str();
                let v = self.decode_rtype();
                map.insert(k, v);
            }
            map
        } else {
            BTreeMap::new()
        };
        let note = if (flags & (1 << 6)) != 0 {
            Some(self.read_str())
        } else {
            None
        };
        let members = if (flags & (1 << 7)) != 0 {
            self.read_str_vec()
        } else {
            Vec::new()
        };
        JsonRType {
            mode,
            length,
            na,
            class,
            class_openness,
            enum_values,
            columns,
            note,
            members,
        }
    }

    fn decode_param(&mut self) -> ParamSpec {
        let tagged = self.read_varint();
        let name = (self.resolve_str)((tagged >> 1) as u32).to_owned();
        if (tagged & 1) == 0 {
            return ParamSpec {
                name,
                type_: None,
                required: false,
                default: None,
            };
        }
        let pflags = self.read_u8();
        let required = (pflags & (1 << 0)) != 0;
        let type_ = ((pflags & (1 << 1)) != 0).then(|| self.decode_rtype());
        let default = match (pflags >> 2) & 0b11 {
            0 => None,
            1 => Some(false),
            2 => Some(true),
            _ => unreachable!(),
        };
        ParamSpec {
            name,
            type_,
            required,
            default,
        }
    }

    fn decode_atomic_mode(&mut self) -> AtomicMode {
        match self.read_u8() {
            0 => AtomicMode::Logical,
            1 => AtomicMode::Integer,
            2 => AtomicMode::Double,
            3 => AtomicMode::Complex,
            4 => AtomicMode::Character,
            _ => unreachable!(),
        }
    }

    fn decode_provenance_tier(&mut self) -> ProvenanceTier {
        match self.read_u8() {
            0 => ProvenanceTier::Authored,
            1 => ProvenanceTier::FormalsAudited,
            2 => ProvenanceTier::Audited,
            _ => unreachable!(),
        }
    }

    fn decode_opt_provenance_tier(&mut self) -> Option<ProvenanceTier> {
        match self.read_u8() {
            0 => None,
            1 => Some(ProvenanceTier::Authored),
            2 => Some(ProvenanceTier::FormalsAudited),
            3 => Some(ProvenanceTier::Audited),
            _ => unreachable!(),
        }
    }

    pub(crate) fn decode_sig(&mut self) -> FunctionSig {
        let flags = self.read_varint() as u32;
        let params_len = self.read_usize();
        let mut params = Vec::with_capacity(params_len);
        for _ in 0..params_len {
            params.push(self.decode_param());
        }
        let return_ = if (flags & SIG_RETURN_CONCRETE) != 0 {
            ReturnSpec::Concrete(self.decode_rtype())
        } else {
            ReturnSpec::Slot(match self.read_u8() {
                0 => ReturnSlot::Arg0,
                1 => ReturnSlot::ConcatOfArgs,
                _ => unreachable!(),
            })
        };
        let no_return = (flags & SIG_NO_RETURN) != 0;
        let network_call = (flags & SIG_NETWORK_CALL) != 0;

        if flags < SIG_HAS_ALIASES {
            return FunctionSig {
                params,
                return_,
                aliases: Vec::new(),
                eval: BTreeMap::new(),
                force: None,
                injection: BTreeMap::new(),
                no_return,
                network_call,
                format_template: None,
                data_mask_source: None,
                schema_effect: None,
                scope_effect: None,
                conditional_scope_effect: None,
                predicate: None,
                assertion: None,
                return_length: None,
                return_mode: None,
                higher_order: None,
                injects: Vec::new(),
                complete_params: None,
                source_relative_path_arg: None,
                provenance: None,
                degraded: DegradedMark::default(),
            };
        }

        let aliases = if (flags & SIG_HAS_ALIASES) != 0 {
            self.read_str_vec()
        } else {
            Vec::new()
        };
        let eval = if (flags & SIG_HAS_EVAL) != 0 {
            let len = self.read_usize();
            let mut map = BTreeMap::new();
            for _ in 0..len {
                let k = self.read_str();
                let v = match self.read_u8() {
                    0 => EvalMode::Normal,
                    1 => EvalMode::QuotedSymbol,
                    2 => EvalMode::QuotedExpression,
                    3 => EvalMode::CapturesPromise,
                    4 => EvalMode::DataMask,
                    5 => EvalMode::TidySelect,
                    _ => unreachable!(),
                };
                map.insert(k, v);
            }
            map
        } else {
            BTreeMap::new()
        };
        let force = if (flags & SIG_HAS_FORCE) != 0 {
            let param = self.read_str();
            let allow_named = self.read_u8() != 0;
            Some(ForceSpec::SoleArgument { param, allow_named })
        } else {
            None
        };
        let injection = if (flags & SIG_HAS_INJECTION) != 0 {
            let len = self.read_usize();
            let mut map = BTreeMap::new();
            for _ in 0..len {
                let k = self.read_str();
                let v = match self.read_u8() {
                    0 => InjectionMode::Splice,
                    1 => InjectionMode::Full,
                    _ => unreachable!(),
                };
                map.insert(k, v);
            }
            map
        } else {
            BTreeMap::new()
        };
        let format_template = if (flags & SIG_HAS_FORMAT_TEMPLATE) != 0 {
            Some(match self.read_u8() {
                0 => FormatTemplateKind::CliMessage,
                1 => FormatTemplateKind::CliVariadicText,
                _ => unreachable!(),
            })
        } else {
            None
        };
        let data_mask_source = if (flags & SIG_HAS_DATA_MASK_SOURCE) != 0 {
            Some(self.read_str())
        } else {
            None
        };
        let schema_effect = if (flags & SIG_HAS_SCHEMA_EFFECT) != 0 {
            Some(match self.read_u8() {
                0 => SchemaEffect::Preserve,
                1 => SchemaEffect::AddNamedArgs,
                2 => SchemaEffect::GroupBy,
                3 => SchemaEffect::Transmute,
                4 => SchemaEffect::Rename,
                5 => SchemaEffect::Relocate,
                6 => SchemaEffect::Select,
                7 => SchemaEffect::Aggregate,
                8 => SchemaEffect::ExpressionValue,
                9 => SchemaEffect::Join,
                10 => SchemaEffect::Pivot,
                _ => unreachable!(),
            })
        } else {
            None
        };
        let scope_effect = if (flags & SIG_HAS_SCOPE_EFFECT) != 0 {
            let _ = self.read_u8();
            Some(ScopeEffect::UnknownBindings)
        } else {
            None
        };
        let conditional_scope_effect = if (flags & SIG_HAS_CONDITIONAL_SCOPE_EFFECT) != 0 {
            let _ = self.read_u8();
            let param = self.read_str();
            let equals = self.read_u8() != 0;
            let _ = self.read_u8();
            Some(ConditionalScopeEffect {
                effect: ScopeEffect::UnknownBindings,
                current_scope_when: CurrentScopeWhen { param, equals },
                default_current_scope: DefaultCurrentScope::TopLevel,
            })
        } else {
            None
        };
        let predicate = if (flags & SIG_HAS_PREDICATE) != 0 {
            let subject_param = self.read_str();
            let target = self.decode_rtype();
            Some(PredicateSpec {
                subject_param,
                target,
            })
        } else {
            None
        };
        let assertion = if (flags & SIG_HAS_ASSERTION) != 0 {
            let subject_param = self.read_str();
            let target = self.decode_rtype();
            let allow_null_param = self.read_opt_str();
            let allow_na_param = self.read_opt_str();
            let collect_param = self.read_opt_str();
            let length_param = self.read_opt_str();
            let allow_missing_param = self.read_opt_str();
            let ptype_param = self.read_opt_str();
            let choices_param = self.read_opt_str();
            let kind = match self.read_u8() {
                0 => AssertionProvenanceKind::StandaloneTypesCheck,
                1 => AssertionProvenanceKind::CheckmateAssert,
                2 => AssertionProvenanceKind::VctrsAssert,
                _ => unreachable!(),
            };
            let fingerprint_params = self.read_str_vec();
            Some(AssertionSpec {
                subject_param,
                target,
                allow_null_param,
                allow_na_param,
                collect_param,
                length_param,
                allow_missing_param,
                ptype_param,
                choices_param,
                provenance: AssertionProvenance {
                    kind,
                    fingerprint_params,
                },
            })
        } else {
            None
        };
        let return_length = if (flags & SIG_HAS_RETURN_LENGTH) != 0 {
            Some(match self.read_u8() {
                0 => ReturnLengthSpec::ParamValue {
                    param: self.read_str(),
                    default_length: self.read_usize(),
                },
                1 => ReturnLengthSpec::ZeroIfAnyParamZero {
                    params: self.read_str_vec(),
                },
                2 => ReturnLengthSpec::ZeroIfAllParamsZero {
                    params: self.read_str_vec(),
                },
                3 => ReturnLengthSpec::SameEmptiness {
                    param: self.read_str(),
                },
                4 => {
                    let value_params = self.read_str_vec();
                    let control_params = self.read_str_vec();
                    let all_values_zero = self.read_opt_str();
                    let any_value_zero = self.read_opt_str();
                    let collapse = (self.read_u8() != 0).then(|| CollapseLengthControl {
                        param: self.read_str(),
                        when: self.read_str(),
                        length: self.read_str(),
                    });
                    let recycle0 = (self.read_u8() != 0).then(|| RecycleZeroLengthControl {
                        param: self.read_str(),
                        when: self.read_str(),
                        any_value_zero: self.read_str(),
                    });
                    ReturnLengthSpec::RecycledValues(Box::new(RecycledValuesLengthSpec {
                        value_params,
                        control_params,
                        all_values_zero,
                        any_value_zero,
                        collapse,
                        recycle0,
                    }))
                }
                _ => unreachable!(),
            })
        } else {
            None
        };
        let return_mode = if (flags & SIG_HAS_RETURN_MODE) != 0 {
            Some(match self.read_u8() {
                0 => ReturnModeSpec::TestTemplate {
                    test: self.read_str(),
                    values: self.read_str_vec(),
                },
                1 => {
                    let params = self.read_str_vec();
                    let modes_len = self.read_usize();
                    let mut modes = BTreeMap::new();
                    for _ in 0..modes_len {
                        let k = self.decode_atomic_mode();
                        let v = match self.read_u8() {
                            0 => InputModeOutcome::Single(self.decode_atomic_mode()),
                            1 => {
                                let len = self.read_usize();
                                let mut ms = Vec::with_capacity(len);
                                for _ in 0..len {
                                    ms.push(self.decode_atomic_mode());
                                }
                                InputModeOutcome::Multiple(ms)
                            }
                            _ => unreachable!(),
                        };
                        modes.insert(k, v);
                    }
                    let empty = (self.read_u8() != 0).then(|| self.decode_atomic_mode());
                    let drop_controls = self.read_str_vec();
                    ReturnModeSpec::InputMode {
                        params,
                        modes,
                        empty,
                        drop_controls,
                    }
                }
                _ => unreachable!(),
            })
        } else {
            None
        };
        let higher_order = if (flags & SIG_HAS_HIGHER_ORDER) != 0 {
            let callback_return_mode = self.read_opt_str();
            let callback_param = self.read_str();
            let callback_position = self.read_usize();
            let args_len = self.read_usize();
            let mut callback_args = Vec::with_capacity(args_len);
            for _ in 0..args_len {
                callback_args.push(match self.read_u8() {
                    0 => CallbackArg::ElementOfArg0,
                    1 => CallbackArg::ElementsOfArg0,
                    2 => CallbackArg::ElementOfArg1,
                    3 => CallbackArg::Unknown,
                    4 => CallbackArg::AccumulatorAndElement,
                    5 => CallbackArg::ElementsAfterCallback,
                    _ => unreachable!(),
                });
            }
            let kind = match self.read_u8() {
                0 => HigherOrderResultKind::ListOfCallbackReturn,
                1 => HigherOrderResultKind::VectorOf,
                2 => HigherOrderResultKind::SameAsArg0,
                3 => HigherOrderResultKind::CallbackReturn,
                4 => HigherOrderResultKind::FirstArg,
                5 => HigherOrderResultKind::Simplify,
                6 => HigherOrderResultKind::FunValueTemplate,
                7 => HigherOrderResultKind::CallbackIdentity,
                _ => unreachable!(),
            };
            let mode = self.read_opt_str();
            let length_arg = self.read_opt_usize();
            let source_arg = self.read_opt_usize();
            let template_position = self.read_opt_usize();
            let rflags = self.read_u8();
            Some(HigherOrderSpec {
                callback_return_mode,
                callback_param,
                callback_position,
                callback_args,
                result: HigherOrderResult {
                    kind,
                    mode,
                    length_arg,
                    source_arg,
                    template_position,
                    unknown_length: (rflags & 1) != 0,
                    include_callback_schema: (rflags & 2) != 0,
                },
            })
        } else {
            None
        };
        let injects = if (flags & SIG_HAS_INJECTS) != 0 {
            let len = self.read_usize();
            let mut out = Vec::with_capacity(len);
            for _ in 0..len {
                out.push(InjectSpec {
                    into: self.read_str_vec(),
                    strings_from: self.read_str_vec(),
                    names: self.read_str_vec(),
                });
            }
            out
        } else {
            Vec::new()
        };
        let complete_params = if (flags & SIG_HAS_COMPLETE_PARAMS) != 0 {
            Some(self.read_u8() != 0)
        } else {
            None
        };
        let source_relative_path_arg = if (flags & SIG_HAS_SOURCE_RELATIVE_PATH_ARG) != 0 {
            Some(self.read_usize())
        } else {
            None
        };
        let provenance = if (flags & SIG_HAS_PROVENANCE) != 0 {
            Some(match self.read_u8() {
                0 => FunctionProvenance::Tier(self.decode_provenance_tier()),
                1 => FunctionProvenance::Claims(ClaimProvenance {
                    return_type: self.decode_opt_provenance_tier(),
                    params: self.decode_opt_provenance_tier(),
                }),
                _ => unreachable!(),
            })
        } else {
            None
        };

        FunctionSig {
            params,
            return_,
            aliases,
            eval,
            force,
            injection,
            no_return,
            network_call,
            format_template,
            data_mask_source,
            schema_effect,
            scope_effect,
            conditional_scope_effect,
            predicate,
            assertion,
            return_length,
            return_mode,
            higher_order,
            injects,
            complete_params,
            source_relative_path_arg,
            provenance,
            degraded: DegradedMark::default(),
        }
    }
}
