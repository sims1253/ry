//! S7 operator registrations are separate from S3's single-receiver methods.

use crate::infer::{match_arguments, semantic_argument_name};
use crate::*;

const MAX_CLASS_DEPTH: usize = 8;
const MAX_EXPANDED_TUPLES: usize = 32;
const MAX_UNION_TERMS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClassDescriptor {
    S3(String),
    S7(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct BindingKey {
    namespace: Option<String>,
    name: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct S7Operators {
    classes: FxMap<BindingKey, Vec<Class>>,
    /// Top-level `Binding <- S7::new_class(...)` definitions with harvested
    /// property types (#1018).
    class_defs: FxMap<BindingKey, S7ClassDef>,
    /// Number of top-level definitions per qualified S7 class name.
    class_def_counts: FxMap<String, usize>,
    events: Vec<MethodEvent>,
    /// Events collected from `.onLoad`/`.onAttach` hooks; replayed after
    /// top-level events so source-time top-level code never sees load-hook
    /// registrations while function bodies (which run after load) do.
    load_hook_events: Vec<MethodEvent>,
    methods: Vec<Operator>,
    /// Ordered deferred effects (registrations, unconditional removals, and
    /// nested calls) recorded per named function body.
    deferred: FxMap<String, Vec<DeferredEffect>>,
}

#[derive(Debug, Clone, PartialEq)]
struct S7ClassDef {
    class_name: String,
    parent: Option<BindingKey>,
    /// `Some(ty)` for a harvested concrete property type, `None` for a property
    /// declared on this class whose read type is open (e.g., `class_any` or a
    /// computed `getter` overriding a parent property, #1018).
    properties: FxMap<String, Option<RType>>,
    ambiguous: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum DeferredEffect {
    Add(Operator),
    Remove {
        symbol: String,
        signature: Vec<Class>,
    },
    Call(String),
}

/// Effective S7 state used for incremental project refinement snapshots so
/// unrelated calls, non-S7 edits, and intra-file offset shifts do not
/// invalidate the incremental path.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct S7OperatorsFingerprint {
    methods: Vec<OperatorFingerprint>,
    referenced_classes: Vec<(BindingKey, Vec<Class>)>,
    class_defs: Vec<(BindingKey, S7ClassDef)>,
    class_def_counts: Vec<(String, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
struct OperatorFingerprint {
    symbol: String,
    signature: Vec<Class>,
    bare: bool,
    from_load_hook: bool,
    added_in: String,
    active_from_file: Option<String>,
    active_until_file: Option<String>,
    excluded: Vec<(Vec<Class>, String)>,
}

#[derive(Debug, Clone, PartialEq)]
struct Operator {
    symbol: String,
    signature: Vec<Class>,
    bare: bool,
    /// Whether this method was installed from `.onLoad`/`.onAttach` (runs
    /// after top-level source evaluation, so top-level arithmetic cannot see it).
    from_load_hook: bool,
    added_in: String,
    /// Top-level `(file, byte_offset)` where this registration runs (`None`
    /// for package load hooks `.onLoad`/`.onAttach`).
    active_from: Option<(String, usize)>,
    /// When unconditionally removed later in source order, records the
    /// `(file, optional_byte_offset)` where removal occurs (`Some(off)` for
    /// top-level removal, `None` for load-hook removal).
    active_until: Option<(String, Option<usize>)>,
    /// Removed sub-signatures subtracted from an unexpanded union registration
    /// along with `(file, optional_byte_offset)` where each removal occurs.
    excluded: Vec<(Vec<Class>, String, Option<usize>)>,
}

#[derive(Debug, Clone, PartialEq)]
enum MethodEvent {
    Add(Operator),
    Remove {
        symbol: String,
        signature: Vec<Class>,
        file: String,
        offset: Option<usize>,
    },
    Call {
        callee: String,
        file: String,
        offset: Option<usize>,
    },
    Bind {
        key: BindingKey,
        class: Option<Class>,
    },
    Alias {
        target: BindingKey,
        source: BindingKey,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Class {
    Any,
    Missing,
    /// `S7::class_expression`: matches `expression(...)` (mode opaque/unknown),
    /// never plain `quote(y)` symbols/calls (`Mode::Language`).
    Expression,
    Builtin(Mode),
    Descriptor(ClassDescriptor),
    Named {
        namespace: Option<String>,
        imported_from: Option<String>,
        name: String,
    },
    Union(Vec<Class>),
}

impl S7Operators {
    #[inline]
    pub(crate) fn has_class_defs(&self) -> bool {
        !self.class_defs.is_empty()
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        for (binding, descriptors) in &other.classes {
            self.classes
                .entry(binding.clone())
                .or_default()
                .extend(descriptors.iter().cloned());
        }
        for (binding, def) in &other.class_defs {
            match self.class_defs.entry(binding.clone()) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(def.clone());
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    slot.get_mut().ambiguous = true;
                }
            }
        }
        for (class_name, count) in &other.class_def_counts {
            *self.class_def_counts.entry(class_name.clone()).or_default() += *count;
        }
        for (fn_name, effects) in &other.deferred {
            self.deferred
                .entry(fn_name.clone())
                .or_default()
                .extend(effects.iter().cloned());
        }
        self.events.extend(other.events.iter().cloned());
        self.load_hook_events
            .extend(other.load_hook_events.iter().cloned());
        if self.has_any_registration() {
            self.rematerialize();
        } else {
            self.methods.clear();
        }
    }

    fn has_any_registration(&self) -> bool {
        self.events
            .iter()
            .chain(self.load_hook_events.iter())
            .any(|event| matches!(event, MethodEvent::Add(_)))
            || self.deferred.values().any(|effects| {
                effects
                    .iter()
                    .any(|effect| matches!(effect, DeferredEffect::Add(_)))
            })
    }

    fn resolve_signature(
        current_bindings: &FxMap<BindingKey, Class>,
        signature: &[Class],
    ) -> Vec<Class> {
        if current_bindings.is_empty() {
            signature.to_vec()
        } else {
            signature
                .iter()
                .map(|slot| resolve_local_class(current_bindings, slot, &mut FxSet::default(), 0))
                .collect()
        }
    }

    fn apply_removal(
        &self,
        symbol: &str,
        signature: &[Class],
        file: &str,
        offset: Option<usize>,
        current_bindings: &FxMap<BindingKey, Class>,
        methods: &mut [Operator],
    ) {
        let resolved_sig = Self::resolve_signature(current_bindings, signature);
        let removed_tuples = expand_signature_tuples(&self.classes, &resolved_sig);
        for existing in methods {
            if existing.active_until.is_some() || existing.symbol != symbol {
                continue;
            }
            if removed_tuples.iter().any(|removed| {
                signatures_equivalent(&self.classes, &existing.signature, removed, 0)
            }) {
                existing.active_until = Some((file.to_string(), offset));
                continue;
            }
            for removed in &removed_tuples {
                if signature_overlaps(&self.classes, &existing.signature, removed, 0) {
                    existing
                        .excluded
                        .push((removed.clone(), file.to_string(), offset));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_deferred<'a>(
        &'a self,
        callee: &'a str,
        file: &str,
        offset: Option<usize>,
        from_load_hook: bool,
        current_bindings: &FxMap<BindingKey, Class>,
        methods: &mut Vec<Operator>,
        visited: &mut FxSet<&'a str>,
    ) {
        if !visited.insert(callee) {
            return;
        }
        let Some(effects) = self.deferred.get(callee) else {
            return;
        };
        for effect in effects {
            match effect {
                DeferredEffect::Add(op) => {
                    let resolved_sig = Self::resolve_signature(current_bindings, &op.signature);
                    for tuple in expand_signature_tuples(&self.classes, &resolved_sig) {
                        methods.push(Operator {
                            symbol: op.symbol.clone(),
                            signature: tuple,
                            bare: op.bare,
                            from_load_hook,
                            added_in: file.to_string(),
                            active_from: offset.map(|off| (file.to_string(), off)),
                            active_until: None,
                            excluded: Vec::new(),
                        });
                    }
                }
                DeferredEffect::Remove { symbol, signature } => {
                    self.apply_removal(symbol, signature, file, offset, current_bindings, methods);
                }
                DeferredEffect::Call(next) => {
                    ry_core::stack::grow(|| {
                        self.replay_deferred(
                            next,
                            file,
                            offset,
                            from_load_hook,
                            current_bindings,
                            methods,
                            visited,
                        );
                    });
                }
            }
        }
    }

    fn replay_event(
        &self,
        event: &MethodEvent,
        from_load_hook: bool,
        current_bindings: &mut FxMap<BindingKey, Class>,
        methods: &mut Vec<Operator>,
    ) {
        match event {
            MethodEvent::Bind { key, class } => {
                if let Some(cls) = class {
                    let resolved =
                        resolve_local_class(current_bindings, cls, &mut FxSet::default(), 0);
                    current_bindings.insert(key.clone(), resolved);
                } else {
                    current_bindings.remove(key);
                }
            }
            MethodEvent::Alias { target, source } => {
                let resolved = current_bindings.get(source).cloned().or_else(|| {
                    self.classes
                        .get(source)
                        .and_then(|defs| match defs.as_slice() {
                            [single] => Some(resolve_local_class(
                                current_bindings,
                                single,
                                &mut FxSet::default(),
                                0,
                            )),
                            _ => None,
                        })
                });
                if let Some(cls) = resolved {
                    current_bindings.insert(target.clone(), cls);
                } else {
                    current_bindings.remove(target);
                }
            }
            MethodEvent::Add(operator) => {
                let resolved_sig = Self::resolve_signature(current_bindings, &operator.signature);
                for tuple in expand_signature_tuples(&self.classes, &resolved_sig) {
                    methods.push(Operator {
                        symbol: operator.symbol.clone(),
                        signature: tuple,
                        bare: operator.bare,
                        from_load_hook,
                        added_in: operator.added_in.clone(),
                        active_from: operator.active_from.clone(),
                        active_until: None,
                        excluded: Vec::new(),
                    });
                }
            }
            MethodEvent::Call {
                callee,
                file,
                offset,
            } => {
                if self.deferred.is_empty() {
                    return;
                }
                self.replay_deferred(
                    callee,
                    file,
                    *offset,
                    from_load_hook,
                    current_bindings,
                    methods,
                    &mut FxSet::default(),
                );
            }
            MethodEvent::Remove {
                symbol,
                signature,
                file,
                offset,
            } => {
                self.apply_removal(symbol, signature, file, *offset, current_bindings, methods);
            }
        }
    }

    fn rematerialize(&mut self) {
        let mut methods = Vec::new();
        let mut current_bindings: FxMap<BindingKey, Class> = FxMap::default();
        for event in &self.events {
            self.replay_event(event, false, &mut current_bindings, &mut methods);
        }
        for event in &self.load_hook_events {
            self.replay_event(event, true, &mut current_bindings, &mut methods);
        }
        self.methods = methods;
    }

    pub(crate) fn fingerprint(&self) -> S7OperatorsFingerprint {
        let mut class_defs: Vec<(BindingKey, S7ClassDef)> = self
            .class_defs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        class_defs.sort_by(|(a, _), (b, _)| a.cmp(b));
        let mut class_def_counts: Vec<(String, usize)> = self
            .class_def_counts
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        class_def_counts.sort_by(|(a, _), (b, _)| a.cmp(b));
        if self.methods.is_empty() {
            return S7OperatorsFingerprint {
                methods: Vec::new(),
                referenced_classes: Vec::new(),
                class_defs,
                class_def_counts,
            };
        }
        // Visit every reachable class binding without a depth cap so edits at
        // or beyond MAX_CLASS_DEPTH always invalidate dependent files.
        let mut visited: FxSet<BindingKey> = FxSet::default();
        for method in &self.methods {
            for class in &method.signature {
                self.collect_referenced_keys(class, &mut visited);
            }
            for (excl_sig, _, _) in &method.excluded {
                for class in excl_sig {
                    self.collect_referenced_keys(class, &mut visited);
                }
            }
        }
        let mut referenced_classes: Vec<(BindingKey, Vec<Class>)> = visited
            .into_iter()
            .filter_map(|key| self.classes.get(&key).map(|defs| (key, defs.clone())))
            .collect();
        referenced_classes.sort_by(|(a, _), (b, _)| a.cmp(b));
        let methods = self
            .methods
            .iter()
            .map(|op| OperatorFingerprint {
                symbol: op.symbol.clone(),
                signature: op.signature.clone(),
                bare: op.bare,
                from_load_hook: op.from_load_hook,
                added_in: op.added_in.clone(),
                active_from_file: op.active_from.as_ref().map(|(file, _)| file.clone()),
                active_until_file: op.active_until.as_ref().map(|(file, _)| file.clone()),
                excluded: op
                    .excluded
                    .iter()
                    .map(|(sig, file, _)| (sig.clone(), file.clone()))
                    .collect(),
            })
            .collect();
        S7OperatorsFingerprint {
            methods,
            referenced_classes,
            class_defs,
            class_def_counts,
        }
    }

    /// Return the unique qualified S7 class name for a proven top-level
    /// `Binding <- S7::new_class(...)` constructor binding (#1018).
    pub(crate) fn constructor_class_name(
        &self,
        namespace: Option<&str>,
        binding: &str,
    ) -> Option<&str> {
        let key = BindingKey {
            namespace: namespace.map(str::to_string),
            name: binding.to_string(),
        };
        let def = self.class_defs.get(&key).or_else(|| {
            namespace.and_then(|_| {
                self.class_defs.get(&BindingKey {
                    namespace: None,
                    name: binding.to_string(),
                })
            })
        })?;
        if def.ambiguous || self.class_def_counts.get(&def.class_name) != Some(&1) {
            return None;
        }
        Some(def.class_name.as_str())
    }

    /// Return the declared `RType` of property `prop` on a uniquely defined S7
    /// class `class_name`, walking its `parent` chain up to `MAX_CLASS_DEPTH`
    /// (#1018).
    pub(crate) fn property_type(&self, class_name: &str, prop: &str) -> Option<RType> {
        if self.class_def_counts.get(class_name) != Some(&1) {
            return None;
        }
        let mut current = self
            .class_defs
            .values()
            .find(|def| def.class_name == class_name && !def.ambiguous)?;
        let mut visited: FxSet<&str> = FxSet::default();
        for _ in 0..MAX_CLASS_DEPTH {
            if !visited.insert(current.class_name.as_str()) {
                break;
            }
            if let Some(ty) = current.properties.get(prop) {
                return ty.clone();
            }
            let Some(parent_key) = current.parent.as_ref() else {
                break;
            };
            let Some(parent_def) = self.class_defs.get(parent_key).filter(|def| {
                !def.ambiguous && self.class_def_counts.get(&def.class_name) == Some(&1)
            }) else {
                break;
            };
            current = parent_def;
        }
        None
    }

    fn collect_referenced_keys(&self, class: &Class, visited: &mut FxSet<BindingKey>) {
        ry_core::stack::grow(|| match class {
            Class::Named {
                namespace,
                imported_from,
                name,
            } => {
                if let Some((key, defs)) =
                    resolve_named_entry(&self.classes, namespace, imported_from, name)
                    && visited.insert(key.clone())
                {
                    for def in defs {
                        self.collect_referenced_keys(def, visited);
                    }
                }
            }
            Class::Union(members) => {
                for member in members {
                    self.collect_referenced_keys(member, visited);
                }
            }
            _ => {}
        });
    }

    fn started_methods_at<'a>(
        &'a self,
        path: &'a str,
        span: Span,
        at_top_level: bool,
    ) -> Vec<&'a Operator> {
        self.methods
            .iter()
            .filter(|op| operator_started_at(op, path, span, at_top_level))
            .collect()
    }

    fn active_methods_at<'a>(
        &'a self,
        path: &'a str,
        span: Span,
        at_top_level: bool,
    ) -> Vec<&'a Operator> {
        self.methods
            .iter()
            .filter(|op| operator_active_at(op, path, span, at_top_level))
            .collect()
    }

    fn resolve_named<'a>(
        &'a self,
        namespace: &Option<String>,
        imported_from: &Option<String>,
        name: &str,
    ) -> Option<&'a [Class]> {
        resolve_named_entry(&self.classes, namespace, imported_from, name).map(|(_, defs)| defs)
    }

    /// Collect all S3 class names that have an S7 operator bridge installed by
    /// the active methods, plus whether any unresolved external descriptor may
    /// bridge an S3 class.
    fn collect_s3_bridges<'a>(&'a self, methods: &[&'a Operator]) -> (FxSet<&'a str>, bool) {
        let mut bridged = FxSet::default();
        let mut unresolved = false;
        for method in methods {
            for class in &method.signature {
                self.collect_class_s3_bridges(class, 0, &mut bridged, &mut unresolved);
            }
        }
        (bridged, unresolved)
    }

    fn collect_class_s3_bridges<'a>(
        &'a self,
        class: &'a Class,
        depth: usize,
        bridged: &mut FxSet<&'a str>,
        unresolved: &mut bool,
    ) {
        if depth >= MAX_CLASS_DEPTH {
            *unresolved = true;
            return;
        }
        match class {
            Class::Descriptor(ClassDescriptor::S3(name)) => {
                bridged.insert(name.as_str());
            }
            Class::Named {
                namespace,
                imported_from,
                name,
            } => match self.resolve_named(namespace, imported_from, name) {
                Some(defs) => {
                    for def in defs {
                        self.collect_class_s3_bridges(def, depth + 1, bridged, unresolved);
                    }
                }
                None => *unresolved = true,
            },
            Class::Union(members) => {
                for member in members {
                    self.collect_class_s3_bridges(member, depth + 1, bridged, unresolved);
                }
            }
            Class::Any
            | Class::Missing
            | Class::Expression
            | Class::Builtin(_)
            | Class::Descriptor(ClassDescriptor::S7(_)) => {}
        }
    }

    fn matches(&self, class: &Class, operand: &RType, depth: usize) -> bool {
        if depth >= MAX_CLASS_DEPTH {
            return true;
        }
        if matches!(class, Class::Missing) {
            return false;
        }
        if operand.class().is_unknown()
            || operand.class().guarded()
            || operand.class().is_storage_proxy()
        {
            return true;
        }
        match class {
            Class::Any => true,
            Class::Missing => false,
            Class::Expression => operand.mode.is_unknown(),
            Class::Builtin(mode) => {
                if operand.class().is_classless() {
                    operand.mode.is_unknown() || operand.mode == *mode
                } else {
                    operand.class().contains(&mode.to_string())
                }
            }
            Class::Descriptor(ClassDescriptor::S3(name)) => operand.class().contains(name),
            Class::Descriptor(ClassDescriptor::S7(name)) => {
                operand.class().contains("S7_object") && operand.class().contains(name)
            }
            Class::Named {
                namespace,
                imported_from,
                name,
            } => match self.resolve_named(namespace, imported_from, name) {
                Some(defs) => defs.iter().any(|def| self.matches(def, operand, depth + 1)),
                None => true,
            },
            Class::Union(members) => members
                .iter()
                .any(|member| self.matches(member, operand, depth + 1)),
        }
    }

    /// Collect all concrete alternatives in `class` that match `operand`, so
    /// subtracted union exclusions reject only removed alternatives while
    /// preserving dispatch through another matching class on the same operand.
    fn collect_matching_alternatives<'a>(
        &'a self,
        class: &'a Class,
        operand: &RType,
        depth: usize,
        out: &mut Vec<&'a Class>,
    ) {
        if depth >= MAX_CLASS_DEPTH {
            out.push(class);
            return;
        }
        match class {
            Class::Union(members) => {
                for member in members {
                    self.collect_matching_alternatives(member, operand, depth + 1, out);
                }
            }
            Class::Named { .. } => {
                if let Some(resolved) = resolve_single_binding(&self.classes, class) {
                    self.collect_matching_alternatives(resolved, operand, depth + 1, out);
                } else if self.matches(class, operand, depth) {
                    out.push(class);
                }
            }
            other => {
                if self.matches(other, operand, depth) {
                    out.push(other);
                }
            }
        }
    }
}

fn operator_started_at(op: &Operator, path: &str, span: Span, at_top_level: bool) -> bool {
    if op.from_load_hook {
        // `.onLoad`/`.onAttach` runs after package top-level source evaluation.
        return !at_top_level;
    }
    if !at_top_level {
        return true;
    }
    match &op.active_from {
        // Operands are evaluated before operator dispatch, so any registration
        // or call finishing at or before the operator's end has already executed.
        Some((add_file, add_offset)) if path == add_file => *add_offset <= span.end,
        _ => true,
    }
}

fn removal_active_at(
    added_in: &str,
    rem_file: &str,
    rem_offset: Option<usize>,
    path: &str,
    span: Span,
    at_top_level: bool,
) -> bool {
    let Some(rem_offset) = rem_offset else {
        // A removal inside `.onLoad`/`.onAttach` runs after top-level code.
        return !at_top_level;
    };
    if !at_top_level {
        // A top-level removal may happen after a function is called while the
        // method was still installed; do not drop dispatch inside function bodies.
        return false;
    }
    if path == rem_file {
        rem_offset <= span.end
    } else {
        path != added_in
    }
}

fn operator_active_at(op: &Operator, path: &str, span: Span, at_top_level: bool) -> bool {
    if !operator_started_at(op, path, span, at_top_level) {
        return false;
    }
    let Some((rem_file, rem_offset)) = &op.active_until else {
        return true;
    };
    !removal_active_at(
        &op.added_in,
        rem_file,
        *rem_offset,
        path,
        span,
        at_top_level,
    )
}

fn resolve_named_entry<'a>(
    classes: &'a FxMap<BindingKey, Vec<Class>>,
    namespace: &Option<String>,
    imported_from: &Option<String>,
    name: &str,
) -> Option<(&'a BindingKey, &'a [Class])> {
    let own = BindingKey {
        namespace: namespace.clone(),
        name: name.to_string(),
    };
    if let Some((key, defs)) = classes.get_key_value(&own) {
        return Some((key, defs.as_slice()));
    }
    imported_from.as_ref().and_then(|pkg| {
        let imported = BindingKey {
            namespace: Some(pkg.clone()),
            name: name.to_string(),
        };
        classes
            .get_key_value(&imported)
            .map(|(key, defs)| (key, defs.as_slice()))
    })
}

fn resolve_single_binding<'a>(
    classes: &'a FxMap<BindingKey, Vec<Class>>,
    class: &'a Class,
) -> Option<&'a Class> {
    let Class::Named {
        namespace,
        imported_from,
        name,
    } = class
    else {
        return None;
    };
    match resolve_named_entry(classes, namespace, imported_from, name) {
        Some((_, [single])) => Some(single),
        _ => None,
    }
}

fn expand_class_alternatives(
    classes: &FxMap<BindingKey, Vec<Class>>,
    class: &Class,
    depth: usize,
    out: &mut Vec<Class>,
) -> bool {
    if depth >= MAX_CLASS_DEPTH {
        return false;
    }
    match class {
        Class::Union(members) => {
            for member in members {
                if !expand_class_alternatives(classes, member, depth + 1, out) {
                    return false;
                }
            }
            true
        }
        Class::Named { .. } => {
            if let Some(resolved) = resolve_single_binding(classes, class) {
                expand_class_alternatives(classes, resolved, depth + 1, out)
            } else {
                if out.len() >= MAX_EXPANDED_TUPLES {
                    return false;
                }
                out.push(class.clone());
                true
            }
        }
        other => {
            if out.len() >= MAX_EXPANDED_TUPLES {
                return false;
            }
            out.push(other.clone());
            true
        }
    }
}

fn expand_signature_tuples(
    classes: &FxMap<BindingKey, Vec<Class>>,
    signature: &[Class],
) -> Vec<Vec<Class>> {
    let mut tuples: Vec<Vec<Class>> = vec![Vec::with_capacity(signature.len())];
    for slot in signature {
        let mut alts = Vec::new();
        if !expand_class_alternatives(classes, slot, 0, &mut alts) || alts.is_empty() {
            return vec![signature.to_vec()];
        }
        if tuples.len().saturating_mul(alts.len()) > MAX_EXPANDED_TUPLES {
            return vec![signature.to_vec()];
        }
        let mut next = Vec::with_capacity(tuples.len() * alts.len());
        for prefix in &tuples {
            for alt in &alts {
                let mut tuple = prefix.clone();
                tuple.push(alt.clone());
                next.push(tuple);
            }
        }
        tuples = next;
    }
    tuples
}

fn class_overlaps(
    classes: &FxMap<BindingKey, Vec<Class>>,
    left: &Class,
    right: &Class,
    depth: usize,
) -> bool {
    if depth >= MAX_CLASS_DEPTH {
        return false;
    }
    if classes_equivalent(classes, left, right, depth) {
        return true;
    }
    if let Some(resolved) = resolve_single_binding(classes, left) {
        return class_overlaps(classes, resolved, right, depth + 1);
    }
    if let Some(resolved) = resolve_single_binding(classes, right) {
        return class_overlaps(classes, left, resolved, depth + 1);
    }
    match (left, right) {
        (Class::Union(members), _) => members
            .iter()
            .any(|member| class_overlaps(classes, member, right, depth + 1)),
        (_, Class::Union(members)) => members
            .iter()
            .any(|member| class_overlaps(classes, left, member, depth + 1)),
        _ => false,
    }
}

fn signature_overlaps(
    classes: &FxMap<BindingKey, Vec<Class>>,
    left: &[Class],
    right: &[Class],
    depth: usize,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| class_overlaps(classes, a, b, depth))
}

fn class_subsumes(
    classes: &FxMap<BindingKey, Vec<Class>>,
    general: &Class,
    specific: &Class,
    depth: usize,
) -> bool {
    if depth >= MAX_CLASS_DEPTH {
        return false;
    }
    if classes_equivalent(classes, general, specific, depth) {
        return true;
    }
    if let Some(resolved) = resolve_single_binding(classes, general) {
        return class_subsumes(classes, resolved, specific, depth + 1);
    }
    if let Some(resolved) = resolve_single_binding(classes, specific) {
        return class_subsumes(classes, general, resolved, depth + 1);
    }
    match general {
        Class::Union(members) => members
            .iter()
            .any(|member| class_subsumes(classes, member, specific, depth + 1)),
        _ => false,
    }
}

fn signature_subsumes(
    classes: &FxMap<BindingKey, Vec<Class>>,
    general: &[Class],
    specific: &[Class],
    depth: usize,
) -> bool {
    general.len() == specific.len()
        && general
            .iter()
            .zip(specific)
            .all(|(g, s)| class_subsumes(classes, g, s, depth))
}

fn classes_equivalent(
    classes: &FxMap<BindingKey, Vec<Class>>,
    left: &Class,
    right: &Class,
    depth: usize,
) -> bool {
    if depth >= MAX_CLASS_DEPTH {
        return false;
    }
    if left == right {
        return true;
    }
    if let Some(resolved) = resolve_single_binding(classes, left) {
        return classes_equivalent(classes, resolved, right, depth + 1);
    }
    if let Some(resolved) = resolve_single_binding(classes, right) {
        return classes_equivalent(classes, left, resolved, depth + 1);
    }
    match (left, right) {
        (Class::Union(a), Class::Union(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| classes_equivalent(classes, x, y, depth + 1))
        }
        _ => false,
    }
}

fn signatures_equivalent(
    classes: &FxMap<BindingKey, Vec<Class>>,
    left: &[Class],
    right: &[Class],
    depth: usize,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| classes_equivalent(classes, a, b, depth))
}

fn expand_union<'a>(ty: &'a RType, out: &mut Vec<&'a RType>) {
    if ty.mode == Mode::Union
        && let Some(members) = ty.members().filter(|m| !m.is_empty())
    {
        for member in members.iter() {
            expand_union(member, out);
        }
        return;
    }
    out.push(ty);
}

fn operand_may_have_s7_bridge(
    ty: &RType,
    bridged_s3: &FxSet<&str>,
    any_unresolved_s3: bool,
) -> bool {
    if ty.class().is_unknown()
        || ty.class().guarded()
        || ty.class().is_storage_proxy()
        || (ty.mode == Mode::Union && ty.members().is_none_or(|m| m.is_empty()))
    {
        return true;
    }
    if ty.class().is_classless() {
        return false;
    }
    if ty.class().contains("S7_object") {
        return true;
    }
    if any_unresolved_s3 {
        return true;
    }
    bridged_s3.iter().any(|cls| ty.class().contains(cls))
}

impl Checker {
    #[cfg(test)]
    pub(crate) fn s7_signature_contains_expression(&self, symbol: &str) -> bool {
        fn has_expression(class: &Class) -> bool {
            match class {
                Class::Expression => true,
                Class::Union(members) => members.iter().any(has_expression),
                _ => false,
            }
        }
        self.fn_table
            .s7_operators
            .methods
            .iter()
            .any(|op| op.symbol == symbol && op.signature.iter().any(has_expression))
    }

    pub(crate) fn s7_operator_may_dispatch(
        &self,
        symbol: &str,
        operands: &[&RType],
        span: Span,
    ) -> bool {
        let at_top_level = self.in_eager_top_level();
        let active = self
            .fn_table
            .s7_operators
            .active_methods_at(&self.path, span, at_top_level);
        if active.is_empty() {
            return false;
        }
        // S7 1.0.0 installs an S3 `Ops` bridge when a method is registered for
        // an S3 class and leaves that bridge installed even after method
        // removal (`method(...) <- NULL`), so bridge eligibility consults all
        // methods started by this point regardless of subsequent removal.
        let started = self
            .fn_table
            .s7_operators
            .started_methods_at(&self.path, span, at_top_level);
        let (bridged_s3, any_unresolved_s3) =
            self.fn_table.s7_operators.collect_s3_bridges(&started);
        // Check S7 bridge eligibility and signature compatibility on the same
        // concrete union member tuple so neither classless operands nor
        // unbridged S3 classes suppress RY040.
        match operands {
            [single] => {
                let mut members = Vec::new();
                expand_union(single, &mut members);
                members.into_iter().any(|operand| {
                    operand_may_have_s7_bridge(operand, &bridged_s3, any_unresolved_s3)
                        && self.s7_concrete_matches(&active, symbol, &[operand], span, at_top_level)
                })
            }
            [left, right] => {
                let mut left_members = Vec::new();
                let mut right_members = Vec::new();
                expand_union(left, &mut left_members);
                expand_union(right, &mut right_members);
                left_members.iter().any(|l| {
                    right_members.iter().any(|r| {
                        (operand_may_have_s7_bridge(l, &bridged_s3, any_unresolved_s3)
                            || operand_may_have_s7_bridge(r, &bridged_s3, any_unresolved_s3))
                            && self.s7_concrete_matches(
                                &active,
                                symbol,
                                &[l, r],
                                span,
                                at_top_level,
                            )
                    })
                })
            }
            _ => false,
        }
    }

    fn s7_concrete_matches(
        &self,
        active: &[&Operator],
        symbol: &str,
        operands: &[&RType],
        span: Span,
        at_top_level: bool,
    ) -> bool {
        active.iter().any(|method| {
            let arity_matches = method.signature.len() == operands.len()
                || (operands.len() == 1
                    && matches!(symbol, "+" | "-")
                    && matches!(method.signature.as_slice(), [_, Class::Missing]));
            if method.symbol != symbol
                || (method.bare && self.fn_table.known_vars.contains("method<-"))
                || !arity_matches
            {
                return false;
            }
            if method.excluded.is_empty() {
                return method
                    .signature
                    .iter()
                    .zip(operands)
                    .all(|(class, operand)| self.fn_table.s7_operators.matches(class, operand, 0));
            }
            let active_exclusions: Vec<&[Class]> = method
                .excluded
                .iter()
                .filter(|(_, rem_file, rem_offset)| {
                    removal_active_at(
                        &method.added_in,
                        rem_file,
                        *rem_offset,
                        &self.path,
                        span,
                        at_top_level,
                    )
                })
                .map(|(sig, _, _)| sig.as_slice())
                .collect();
            if active_exclusions.is_empty() {
                return method
                    .signature
                    .iter()
                    .zip(operands)
                    .all(|(class, operand)| self.fn_table.s7_operators.matches(class, operand, 0));
            }
            // Check per-alternative exclusions so removing `cls_33` still lets
            // an operand carrying `c("cls_33", "cls_32")` dispatch via `cls_32`.
            let mut slot_alts: Vec<Vec<&Class>> = Vec::with_capacity(method.signature.len());
            for (index, slot) in method.signature.iter().enumerate() {
                if let Some(operand) = operands.get(index) {
                    let mut alts = Vec::new();
                    self.fn_table
                        .s7_operators
                        .collect_matching_alternatives(slot, operand, 0, &mut alts);
                    if alts.is_empty() {
                        return false;
                    }
                    slot_alts.push(alts);
                } else {
                    slot_alts.push(vec![slot]);
                }
            }
            match slot_alts.as_slice() {
                [first] => first.iter().any(|a| {
                    let candidate = [(*a).clone()];
                    !active_exclusions.iter().any(|excl| {
                        signature_subsumes(&self.fn_table.s7_operators.classes, excl, &candidate, 0)
                    })
                }),
                [first, second] => first.iter().any(|a| {
                    second.iter().any(|b| {
                        let candidate = [(*a).clone(), (*b).clone()];
                        !active_exclusions.iter().any(|excl| {
                            signature_subsumes(
                                &self.fn_table.s7_operators.classes,
                                excl,
                                &candidate,
                                0,
                            )
                        })
                    })
                }),
                _ => false,
            }
        })
    }

    pub(crate) fn collect_s7_operators_with_attachments(
        &mut self,
        stmts: &[Stmt],
        attached: Vec<String>,
    ) {
        let attached_selections: HashMap<String, ry_workspace::AttachmentSelection> =
            if attached.is_empty() {
                HashMap::new()
            } else {
                ry_workspace::packages::stmts_attached_packages(
                    stmts,
                    &self.user_stubs,
                    &self.package_facts.pre_attached,
                )
                .selections
                .into_iter()
                .collect()
            };
        let s7_bare_in_scope = self.imported_from.values().any(|pkg| pkg == "S7")
            || self
                .package_facts
                .namespace_imports
                .as_ref()
                .is_some_and(|imports| imports.contains_key("S7"))
            || self.package_facts.pre_attached.contains("S7")
            || self.bare_loaded.contains("S7")
            || attached.iter().any(|pkg| pkg == "S7");
        let mut collector = S7Collector {
            checker: self,
            s7_bare_in_scope,
            attached,
            attached_selections,
            inventory: S7Operators::default(),
            seen_binding_keys: FxSet::default(),
            seen_top_level_calls: FxSet::default(),
            in_load_hook: false,
            fn_scopes: Vec::new(),
            depth: 0,
        };
        ry_core::stack::grow(|| collector.walk_stmts(stmts, false, None));
        let inventory = collector.inventory;
        Arc::make_mut(&mut self.fn_table)
            .s7_operators
            .extend(&inventory);
    }
}

struct FnScopeFrame {
    owner: String,
    /// Functions defined directly in this frame (for nested sibling closures).
    all_local_fns: FxSet<String>,
    /// Functions defined so far in execution order.
    defined_fns: FxSet<String>,
    /// Callable names (parameters and unconditional function definitions seen
    /// so far) that shadow enclosing scopes in R's `mode = "function"` lookup.
    shadowed_fns: FxSet<String>,
    /// Local class bindings in execution order (`None` = shadowed by a non-class).
    local_classes: FxMap<String, Option<Class>>,
    /// Deduplicates repeated calls to the same callee between local method
    /// registrations/removals inside this function body.
    seen_calls: FxSet<String>,
}

struct S7Collector<'a> {
    checker: &'a Checker,
    s7_bare_in_scope: bool,
    attached: Vec<String>,
    attached_selections: HashMap<String, ry_workspace::AttachmentSelection>,
    inventory: S7Operators,
    /// Top-level class binding keys unconditionally bound so far in this file,
    /// used to decide when a rebind resets top-level call deduplication.
    seen_binding_keys: FxSet<BindingKey>,
    /// Deduplicates repeated top-level calls to the same callee between removals
    /// or rebindings of existing class bindings.
    seen_top_level_calls: FxSet<(&'a str, bool)>,
    in_load_hook: bool,
    /// Enclosing lexical function scopes for resolving nested helper calls and
    /// local shadowing accurately.
    fn_scopes: Vec<FnScopeFrame>,
    depth: usize,
}

impl<'a> S7Collector<'a> {
    fn push_event(&mut self, event: MethodEvent) {
        if self.in_load_hook {
            self.inventory.load_hook_events.push(event);
        } else {
            self.inventory.events.push(event);
        }
    }

    fn push_deferred_call(&mut self, caller: &str, target: String) {
        let should_push = self
            .fn_scopes
            .last_mut()
            .is_none_or(|frame| frame.seen_calls.insert(target.clone()));
        if should_push {
            self.inventory
                .deferred
                .entry(caller.to_string())
                .or_default()
                .push(DeferredEffect::Call(target));
        }
    }

    fn note_reachable_callee(
        &mut self,
        callee: &'a str,
        current_fn: Option<&str>,
        site_offset: usize,
    ) {
        let qualified = crate::resolve::split_qualified(callee);
        if let Some((pkg, _)) = qualified
            && self.checker.namespace.as_deref() != Some(pkg)
        {
            // A call qualified to another package (e.g. `base::identity(1)`)
            // never resolves to a local registrar in this file or package.
            return;
        }
        let bare = semantic_argument_name(crate::semantic_lists::bare_name(callee));
        if bare.is_empty() {
            return;
        }
        if let Some(caller) = current_fn {
            if qualified.is_some() {
                self.push_deferred_call(caller, bare.to_string());
                return;
            }
            let mut targets = Vec::new();
            let mut stopped = false;
            for (idx, frame) in self.fn_scopes.iter().enumerate().rev() {
                let is_innermost = idx + 1 == self.fn_scopes.len();
                let fns = if is_innermost {
                    &frame.defined_fns
                } else {
                    &frame.all_local_fns
                };
                if fns.contains(bare) {
                    targets.push(format!("{}::{bare}", frame.owner));
                    if frame.shadowed_fns.contains(bare) {
                        stopped = true;
                        break;
                    }
                } else if frame.shadowed_fns.contains(bare) {
                    stopped = true;
                    break;
                }
            }
            if !stopped {
                targets.push(bare.to_string());
            }
            for target in targets {
                self.push_deferred_call(caller, target);
            }
        } else {
            let key = (bare, self.in_load_hook);
            if self.seen_top_level_calls.insert(key) {
                self.push_event(MethodEvent::Call {
                    callee: bare.to_string(),
                    file: self.checker.path.clone(),
                    offset: (!self.in_load_hook).then_some(site_offset),
                });
            }
        }
    }

    fn is_base_call_of(&self, func: &Expr, names: &[&str]) -> bool {
        let Some(raw) = ident_name(func) else {
            return false;
        };
        if let Some((pkg, member)) = crate::resolve::split_qualified(raw) {
            return pkg == "base" && names.contains(&semantic_argument_name(member));
        }
        let bare = semantic_argument_name(raw);
        names.contains(&bare) && !self.is_fn_shadowed(bare)
    }

    fn is_fn_shadowed(&self, bare: &str) -> bool {
        self.checker.fn_table.known_vars.contains(bare)
            || self.fn_scopes.iter().enumerate().any(|(idx, frame)| {
                let is_innermost = idx + 1 == self.fn_scopes.len();
                let fns = if is_innermost {
                    &frame.defined_fns
                } else {
                    &frame.all_local_fns
                };
                fns.contains(bare) || frame.shadowed_fns.contains(bare)
            })
    }

    fn is_unconditional_return(&self, stmt: &Stmt) -> bool {
        match stmt {
            Stmt::Return { .. } => !self.is_fn_shadowed("return"),
            Stmt::Expr(Expr::Call { func, .. }) => self.is_base_call_of(func, &["return"]),
            _ => false,
        }
    }

    fn is_base_non_invoking_wrapper(&self, func: &Expr) -> bool {
        self.is_base_call_of(func, &["return", "invisible"])
    }

    fn s7_name(&self, expr: &Expr, wanted: &str) -> bool {
        let Some(raw) = ident_name(expr) else {
            return false;
        };
        if !self.s7_bare_in_scope {
            return raw.starts_with("S7::")
                && crate::resolve::split_qualified(raw).is_some_and(|(pkg, member)| {
                    pkg == "S7" && semantic_argument_name(member) == wanted
                });
        }
        if let Some((package, member)) = crate::resolve::split_qualified(raw) {
            return package == "S7" && semantic_argument_name(member) == wanted;
        }
        let name = semantic_argument_name(raw);
        let binding = if wanted == "method" {
            "method<-"
        } else {
            wanted
        };
        name == wanted
            && !self.checker.fn_table.known_vars.contains(binding)
            && (self
                .checker
                .imported_from
                .get(binding)
                .is_some_and(|pkg| pkg == "S7")
                || self
                    .checker
                    .package_facts
                    .namespace_imports
                    .as_ref()
                    .is_some_and(|imports| {
                        imports
                            .get("S7")
                            .is_some_and(|names| !names.contains(binding))
                    })
                || (self.checker.package_facts.pre_attached.contains("S7")
                    && self
                        .checker
                        .package_facts
                        .pre_attached_selections
                        .get("S7")
                        .is_none_or(|sel| sel.may_attach(binding)))
                || (self.checker.bare_loaded.contains("S7")
                    && self.checker.package_may_attach_name(
                        "S7",
                        binding,
                        crate::resolve::StubLookup::Ordinary,
                    ))
                || (self.attached.iter().any(|pkg| pkg == "S7")
                    && self
                        .attached_selections
                        .get("S7")
                        .is_none_or(|sel| sel.may_attach(binding))))
    }

    fn class_constructor(&self, expr: &Expr, depth: usize, cap_as_any: bool) -> Option<Class> {
        if depth >= MAX_CLASS_DEPTH {
            return cap_as_any.then_some(Class::Any);
        }
        let Expr::Call { func, args, .. } = expr else {
            return None;
        };
        if self.s7_name(func, "new_union") {
            let mut members = Vec::with_capacity(args.len());
            for arg in args {
                if members.len() >= MAX_UNION_TERMS {
                    return cap_as_any.then_some(Class::Any);
                }
                let member = self.descriptor_bounded(&arg.value, depth + 1, cap_as_any)?;
                if !members.contains(&member) {
                    members.push(member);
                }
            }
            return match members.len() {
                0 => None,
                _ => flatten_union(members, cap_as_any),
            };
        }
        let s3 = self.s7_name(func, "new_S3_class");
        if !s3 && !self.s7_name(func, "new_class") {
            return None;
        }
        let formal = if s3 { "class" } else { "name" };
        let argument = args
            .iter()
            .find(|arg| arg.name.as_deref() == Some(formal))
            .or_else(|| args.iter().find(|arg| arg.name.is_none()))?;
        let name = match &argument.value {
            Expr::String(name, _) => name.clone(),
            Expr::Call { func, args, .. }
                if s3
                    && ident_name(func)
                        .map(crate::semantic_lists::bare_name)
                        .is_some_and(|n| n == "c") =>
            {
                match args.first().map(|a| &a.value) {
                    Some(Expr::String(first, _)) => first.clone(),
                    _ => return None,
                }
            }
            _ => return None,
        };
        if s3 {
            Some(Class::Descriptor(ClassDescriptor::S3(name)))
        } else {
            let package = args
                .iter()
                .find(|arg| arg.name.as_deref() == Some("package"))
                .and_then(|arg| match &arg.value {
                    Expr::String(package, _) => Some(package.as_str()),
                    _ => None,
                })
                .or(self.checker.namespace.as_deref());
            let qualified = match package.filter(|package| !package.is_empty()) {
                Some(package) => format!("{package}::{name}"),
                None => name,
            };
            Some(Class::Descriptor(ClassDescriptor::S7(qualified)))
        }
    }

    fn builtin_class(&self, expr: &Expr) -> Option<Class> {
        let raw = match expr {
            Expr::Null(_) => return Some(Class::Builtin(Mode::Null)),
            Expr::Ident { name, .. } => name.as_str(),
            _ => return None,
        };
        if !self.s7_bare_in_scope && !raw.starts_with("S7::") {
            return None;
        }
        let candidate = match crate::resolve::split_qualified(raw) {
            Some(("S7", member)) => semantic_argument_name(member),
            Some(_) => return None,
            None => semantic_argument_name(raw),
        };
        let class = match candidate {
            "class_any" => Class::Any,
            "class_missing" => Class::Missing,
            "class_expression" => Class::Expression,
            "class_logical" => Class::Builtin(Mode::Logical),
            "class_integer" => Class::Builtin(Mode::Integer),
            "class_double" => Class::Builtin(Mode::Double),
            "class_character" => Class::Builtin(Mode::Character),
            "class_complex" => Class::Builtin(Mode::Complex),
            "class_raw" => Class::Builtin(Mode::Raw),
            "class_list" => Class::Builtin(Mode::List),
            "class_function" => Class::Builtin(Mode::Function),
            "class_environment" => Class::Builtin(Mode::Environment),
            "class_call" | "class_name" | "class_language" => Class::Builtin(Mode::Language),
            "class_numeric" => Class::Union(vec![
                Class::Builtin(Mode::Integer),
                Class::Builtin(Mode::Double),
            ]),
            "class_atomic" => Class::Union(vec![
                Class::Builtin(Mode::Logical),
                Class::Builtin(Mode::Integer),
                Class::Builtin(Mode::Double),
                Class::Builtin(Mode::Complex),
                Class::Builtin(Mode::Character),
                Class::Builtin(Mode::Raw),
            ]),
            "class_vector" => Class::Union(vec![
                Class::Builtin(Mode::Logical),
                Class::Builtin(Mode::Integer),
                Class::Builtin(Mode::Double),
                Class::Builtin(Mode::Complex),
                Class::Builtin(Mode::Character),
                Class::Builtin(Mode::Raw),
                Class::Builtin(Mode::List),
                Class::Expression,
            ]),
            "class_data.frame" => Class::Descriptor(ClassDescriptor::S3("data.frame".into())),
            "class_Date" => Class::Descriptor(ClassDescriptor::S3("Date".into())),
            "class_POSIXct" => Class::Descriptor(ClassDescriptor::S3("POSIXct".into())),
            "class_POSIXlt" => Class::Descriptor(ClassDescriptor::S3("POSIXlt".into())),
            "class_POSIXt" => Class::Descriptor(ClassDescriptor::S3("POSIXt".into())),
            "class_factor" => Class::Descriptor(ClassDescriptor::S3("factor".into())),
            "class_formula" => Class::Descriptor(ClassDescriptor::S3("formula".into())),
            _ => return None,
        };
        self.s7_name(expr, candidate).then_some(class)
    }

    fn descriptor_bounded(&self, expr: &Expr, depth: usize, cap_as_any: bool) -> Option<Class> {
        if depth >= MAX_CLASS_DEPTH {
            return cap_as_any.then_some(Class::Any);
        }
        if let Some(builtin) = self.builtin_class(expr) {
            return Some(builtin);
        }
        if let Some(constructed) = self.class_constructor(expr, depth, cap_as_any) {
            return Some(constructed);
        }
        if let Expr::BinOp {
            op: BinOpKind::Or,
            lhs,
            rhs,
            ..
        } = expr
        {
            // Flatten `a | b | c | ...` iteratively so arbitrarily long boolean
            // `|` chains in non-S7 code stay stack-safe on parse, clone, and drop.
            let mut work = vec![rhs.as_ref(), lhs.as_ref()];
            let mut terms: Vec<&Expr> = Vec::new();
            while let Some(node) = work.pop() {
                if let Expr::BinOp {
                    op: BinOpKind::Or,
                    lhs,
                    rhs,
                    ..
                } = node
                {
                    if terms.len() + work.len() >= MAX_UNION_TERMS {
                        return cap_as_any.then_some(Class::Any);
                    }
                    work.push(rhs.as_ref());
                    work.push(lhs.as_ref());
                } else {
                    terms.push(node);
                    if terms.len() > MAX_UNION_TERMS {
                        return cap_as_any.then_some(Class::Any);
                    }
                }
            }
            let mut members = Vec::with_capacity(terms.len());
            for term in terms {
                let member = self.descriptor_bounded(term, depth + 1, cap_as_any)?;
                if !members.contains(&member) {
                    members.push(member);
                }
            }
            return match members.len() {
                0 => None,
                _ => flatten_union(members, cap_as_any),
            };
        }
        let raw = ident_name(expr)?;
        if let Some((pkg, member)) = crate::resolve::split_qualified(raw) {
            return Some(Class::Named {
                namespace: Some(pkg.into()),
                imported_from: None,
                name: semantic_argument_name(member).into(),
            });
        }
        let name = semantic_argument_name(raw);
        for frame in self.fn_scopes.iter().rev() {
            if let Some(local) = frame.local_classes.get(name) {
                return local.clone();
            }
        }
        Some(Class::Named {
            namespace: self.checker.namespace.clone(),
            imported_from: self.checker.imported_from.get(name).cloned(),
            name: name.into(),
        })
    }

    fn parse_signature(&self, expr: &Expr) -> Option<Vec<Class>> {
        match expr {
            Expr::Call { func, args, .. }
                if ident_name(func)
                    .is_some_and(|n| matches!(n, "list" | "base::list" | "base:::list")) =>
            {
                args.iter()
                    .map(|arg| self.descriptor_bounded(&arg.value, 0, true))
                    .collect::<Option<Vec<_>>>()
            }
            other => self
                .descriptor_bounded(other, 0, true)
                .map(|class| vec![class]),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_registration(
        &mut self,
        func: &Expr,
        generic: &Expr,
        signature: &Expr,
        value: &Expr,
        site_offset: usize,
        conditional: bool,
        current_fn: Option<&str>,
    ) {
        let Some(symbol) = operator_generic_symbol(generic) else {
            return;
        };
        let Some(signature) = self.parse_signature(signature) else {
            return;
        };
        if signature.len() != if symbol == "!" { 1 } else { 2 } {
            return;
        }
        if matches!(value, Expr::Null(_)) {
            if !conditional {
                if let Some(fn_name) = current_fn {
                    if let Some(frame) = self.fn_scopes.last_mut() {
                        frame.seen_calls.clear();
                    }
                    self.inventory
                        .deferred
                        .entry(fn_name.to_string())
                        .or_default()
                        .push(DeferredEffect::Remove {
                            symbol: symbol.into(),
                            signature,
                        });
                } else {
                    self.seen_top_level_calls.clear();
                    let offset = (!self.in_load_hook).then_some(site_offset);
                    self.push_event(MethodEvent::Remove {
                        symbol: symbol.into(),
                        signature,
                        file: self.checker.path.clone(),
                        offset,
                    });
                }
            }
            return;
        }
        let operator = Operator {
            symbol: symbol.into(),
            signature,
            bare: ident_name(func).is_some_and(|name| !name.contains("::")),
            from_load_hook: self.in_load_hook,
            added_in: self.checker.path.clone(),
            active_from: (!self.in_load_hook && current_fn.is_none())
                .then(|| (self.checker.path.clone(), site_offset)),
            active_until: None,
            excluded: Vec::new(),
        };
        if let Some(fn_name) = current_fn {
            if let Some(frame) = self.fn_scopes.last_mut() {
                frame.seen_calls.clear();
            }
            self.inventory
                .deferred
                .entry(fn_name.to_string())
                .or_default()
                .push(DeferredEffect::Add(operator));
        } else {
            self.push_event(MethodEvent::Add(operator));
        }
    }

    fn record_class_binding(&mut self, target: &Expr, value: &Expr, conditional: bool) {
        let Some(binding) = ident_name(target) else {
            return;
        };
        let explicit_s7 = self
            .class_constructor(value, 0, false)
            .or_else(|| self.builtin_class(value));
        let is_explicit_s7 = explicit_s7.is_some();
        let direct_class = explicit_s7.or_else(|| match value {
            Expr::BinOp {
                op: BinOpKind::Or, ..
            } => self.descriptor_bounded(value, 0, false),
            _ => None,
        });
        if let Some(class) = direct_class {
            let key = BindingKey {
                namespace: self.checker.namespace.clone(),
                name: semantic_argument_name(binding).into(),
            };
            if let Class::Descriptor(ClassDescriptor::S7(ref class_name)) = class
                && let Some(def) = self.extract_s7_class_def(value, class_name, conditional)
            {
                *self
                    .inventory
                    .class_def_counts
                    .entry(class_name.clone())
                    .or_default() += 1;
                match self.inventory.class_defs.entry(key.clone()) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(def);
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        slot.get_mut().ambiguous = true;
                    }
                }
            }
            self.inventory
                .classes
                .entry(key.clone())
                .or_default()
                .push(class.clone());
            let was_bound = self.seen_binding_keys.contains(&key);
            if conditional {
                self.seen_binding_keys.remove(&key);
                self.push_event(MethodEvent::Bind { key, class: None });
            } else {
                self.seen_binding_keys.insert(key.clone());
                self.push_event(MethodEvent::Bind {
                    key,
                    class: Some(class),
                });
            }
            if is_explicit_s7 || was_bound {
                self.seen_top_level_calls.clear();
            }
            return;
        }
        // Plain identifier alias (`old <- W`): resolve during replay against
        // both same-file bindings and merged cross-file class definitions.
        if let Some(rhs_raw) = ident_name(value) {
            let key = BindingKey {
                namespace: self.checker.namespace.clone(),
                name: semantic_argument_name(binding).into(),
            };
            let rhs_key = if let Some((pkg, member)) = crate::resolve::split_qualified(rhs_raw) {
                BindingKey {
                    namespace: Some(pkg.into()),
                    name: semantic_argument_name(member).into(),
                }
            } else {
                BindingKey {
                    namespace: self.checker.namespace.clone(),
                    name: semantic_argument_name(rhs_raw).into(),
                }
            };
            let was_bound = self.seen_binding_keys.contains(&key);
            if conditional {
                self.seen_binding_keys.remove(&key);
                self.push_event(MethodEvent::Bind { key, class: None });
            } else {
                self.seen_binding_keys.insert(key.clone());
                self.push_event(MethodEvent::Alias {
                    target: key,
                    source: rhs_key,
                });
            }
            if was_bound {
                self.seen_top_level_calls.clear();
            }
            return;
        }
        if self.inventory.class_defs.is_empty() && self.seen_binding_keys.is_empty() {
            return;
        }
        let key = BindingKey {
            namespace: self.checker.namespace.clone(),
            name: semantic_argument_name(binding).into(),
        };
        if let Some(def) = self.inventory.class_defs.get_mut(&key) {
            def.ambiguous = true;
        }
        if self.seen_binding_keys.remove(&key) {
            self.push_event(MethodEvent::Bind { key, class: None });
            self.seen_top_level_calls.clear();
        }
    }

    /// Harvest `parent` and `properties = list(...)` types from a top-level
    /// `S7::new_class(...)` call (#1018).
    fn extract_s7_class_def(
        &self,
        expr: &Expr,
        class_name: &str,
        conditional: bool,
    ) -> Option<S7ClassDef> {
        let Expr::Call { func, args, .. } = expr else {
            return None;
        };
        if !self.s7_name(func, "new_class") {
            return None;
        }
        let matched = match_arguments(crate::semantic_lists::S7_NEW_CLASS_FORMALS, args);
        let parent = matched.arg_for_param(1).and_then(|idx| {
            let ident = ident_name(&args[idx].value)?;
            if self.s7_name(&args[idx].value, "S7_object")
                || self.builtin_class(&args[idx].value).is_some()
            {
                return None;
            }
            if let Some((pkg, member)) = crate::resolve::split_qualified(ident) {
                Some(BindingKey {
                    namespace: Some(pkg.into()),
                    name: semantic_argument_name(member).into(),
                })
            } else {
                Some(BindingKey {
                    namespace: self.checker.namespace.clone(),
                    name: semantic_argument_name(ident).into(),
                })
            }
        });
        let mut properties = FxMap::default();
        if let Some(props_idx) = matched.arg_for_param(3)
            && let Expr::Call {
                func: list_func,
                args: prop_args,
                ..
            } = &args[props_idx].value
            && ident_name(list_func).is_some_and(|head| {
                let semantic = semantic_argument_name(head);
                semantic == "list"
                    || crate::resolve::split_qualified(semantic)
                        .is_some_and(|(pkg, member)| pkg == "base" && member == "list")
            })
        {
            for prop_arg in prop_args {
                let Some(prop_name) = prop_arg.name.as_deref() else {
                    continue;
                };
                // Record every declared property (including `None` for computed
                // getters or `class_any`) so child overrides stop parent lookup.
                properties.insert(
                    prop_name.to_string(),
                    self.s7_property_spec_to_rtype(&prop_arg.value),
                );
            }
        }
        Some(S7ClassDef {
            class_name: class_name.to_string(),
            parent,
            properties,
            ambiguous: conditional,
        })
    }

    fn s7_property_spec_to_rtype(&self, expr: &Expr) -> Option<RType> {
        let class_expr = if let Expr::Call { func, args, .. } = expr
            && self.s7_name(func, "new_property")
        {
            let matched = match_arguments(crate::semantic_lists::S7_NEW_PROPERTY_FORMALS, args);
            // A computed `getter` does not validate its return value against
            // `class` at read time in S7.
            if matched
                .arg_for_param(1)
                .is_some_and(|idx| !matches!(args[idx].value, Expr::Null(_)))
            {
                return None;
            }
            let class_idx = matched.arg_for_param(0)?;
            &args[class_idx].value
        } else {
            expr
        };
        let descriptor = self.descriptor_bounded(class_expr, 0, false)?;
        s7_class_to_rtype(&descriptor)
    }

    fn record_local_class_binding(&mut self, target: &Expr, value: &Expr, conditional: bool) {
        let Some(binding) = ident_name(target) else {
            return;
        };
        if crate::resolve::split_qualified(binding).is_some() {
            return;
        }
        let name = semantic_argument_name(binding).to_string();
        let parsed = self.descriptor_bounded(value, 0, false);
        let Some(frame) = self.fn_scopes.last_mut() else {
            return;
        };
        if !conditional {
            frame.local_classes.insert(name, parsed);
            return;
        }
        if let Some(class) = parsed {
            let merged = match frame.local_classes.get(&name) {
                Some(Some(prev)) => flatten_union(vec![prev.clone(), class], false),
                _ => {
                    let outer = Class::Named {
                        namespace: self.checker.namespace.clone(),
                        imported_from: self.checker.imported_from.get(&name).cloned(),
                        name: name.clone(),
                    };
                    flatten_union(vec![outer, class], false)
                }
            };
            frame.local_classes.insert(name, merged);
        }
    }

    fn walk_stmts(&mut self, stmts: &'a [Stmt], conditional: bool, current_fn: Option<&str>) {
        for stmt in stmts {
            self.walk_stmt(stmt, conditional, current_fn);
            if current_fn.is_some() && self.is_unconditional_return(stmt) {
                break;
            }
        }
    }

    fn walk_stmt(&mut self, stmt: &'a Stmt, conditional: bool, current_fn: Option<&str>) {
        let depth = self.depth;
        self.depth = depth + 1;
        ry_core::stack::grow_depth(depth, || {
            self.walk_stmt_inner(stmt, conditional, current_fn)
        });
        self.depth = depth;
    }

    fn walk_stmt_inner(&mut self, stmt: &'a Stmt, conditional: bool, current_fn: Option<&str>) {
        match stmt {
            Stmt::Assign {
                target,
                value,
                span,
            } => {
                let value = match value {
                    Expr::BinOp {
                        op: BinOpKind::SuperAssign,
                        rhs,
                        ..
                    } => rhs.as_ref(),
                    other => other,
                };
                self.walk_assignment(target, value, span.end, conditional, current_fn);
            }
            Stmt::FunctionDef { .. } => {}
            Stmt::Expr(expr) => self.walk_expr(expr, conditional, current_fn),
            Stmt::If {
                cond, then, else_, ..
            } => {
                self.walk_expr(cond, conditional, current_fn);
                self.walk_stmts(then, true, current_fn);
                if let Some(else_) = else_ {
                    self.walk_stmts(else_, true, current_fn);
                }
            }
            Stmt::For { iter, body, .. } => {
                self.walk_expr(iter, conditional, current_fn);
                self.walk_stmts(body, true, current_fn);
            }
            Stmt::While { cond, body, .. } => {
                self.walk_expr(cond, conditional, current_fn);
                self.walk_stmts(body, true, current_fn);
            }
            Stmt::Return { value, .. } => {
                if let Some(value) = value {
                    self.walk_expr(value, conditional, current_fn);
                }
            }
        }
    }

    fn walk_assignment(
        &mut self,
        target: &'a Expr,
        value: &'a Expr,
        site_offset: usize,
        conditional: bool,
        current_fn: Option<&str>,
    ) {
        if current_fn.is_none() {
            self.record_class_binding(target, value, conditional);
        } else {
            self.record_local_class_binding(target, value, conditional);
        }
        if let Expr::Call { func, args, .. } = target
            && self.s7_name(func, "method")
            && let Some((generic, signature)) = registration_arguments(args)
        {
            self.walk_expr(value, conditional, current_fn);
            self.record_registration(
                func,
                generic,
                signature,
                value,
                site_offset,
                conditional,
                current_fn,
            );
            return;
        }
        if let (Some(name), Expr::Function { params, body, .. }) = (ident_name(target), value) {
            let semantic = semantic_argument_name(name);
            if current_fn.is_none() && matches!(semantic, ".onLoad" | ".onAttach") {
                let prev = self.in_load_hook;
                self.in_load_hook = true;
                self.walk_stmts(body, false, None);
                self.in_load_hook = prev;
            } else {
                if let Some(frame) = self.fn_scopes.last_mut() {
                    frame.defined_fns.insert(semantic.to_string());
                    if !conditional {
                        frame.shadowed_fns.insert(semantic.to_string());
                    }
                }
                let owner = match current_fn {
                    Some(outer) => format!("{outer}::{semantic}"),
                    None => semantic.to_string(),
                };
                let frame = scan_fn_scope(&owner, params, body);
                self.fn_scopes.push(frame);
                self.walk_stmts(body, false, Some(&owner));
                self.fn_scopes.pop();
            }
            return;
        }
        // In R, `install <- NULL` binds a non-function, which `mode = "function"`
        // lookup skips to find an enclosing function. Clear any prior local
        // function shadow when a proven non-function overwrites it; only clear
        // `defined_fns` when the overwrite is unconditional so a skipped
        // conditional assignment preserves the nested callable.
        if let Some(name) = ident_name(target)
            && is_proven_non_function(value)
            && let Some(frame) = self.fn_scopes.last_mut()
        {
            let semantic = semantic_argument_name(name);
            frame.shadowed_fns.remove(semantic);
            if !conditional {
                frame.defined_fns.remove(semantic);
            }
        }
        self.walk_expr(target, conditional, current_fn);
        self.walk_expr(value, conditional, current_fn);
    }

    fn walk_expr(&mut self, expr: &'a Expr, conditional: bool, current_fn: Option<&str>) {
        let depth = self.depth;
        self.depth = depth + 1;
        ry_core::stack::grow_depth(depth, || {
            self.walk_expr_inner(expr, conditional, current_fn)
        });
        self.depth = depth;
    }

    fn walk_expr_inner(&mut self, expr: &'a Expr, conditional: bool, current_fn: Option<&str>) {
        match expr {
            Expr::Block { body, .. } => self.walk_stmts(body, conditional, current_fn),
            Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                rhs,
                span,
            } => self.walk_assignment(lhs, rhs, span.end, conditional, current_fn),
            Expr::BinOp { op, lhs, rhs, .. } => {
                self.walk_expr(lhs, conditional, current_fn);
                let rhs_cond = conditional || matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr);
                self.walk_expr(rhs, rhs_cond, current_fn);
            }
            Expr::UnaryOp { expr, .. } => self.walk_expr(expr, conditional, current_fn),
            Expr::Index { base, args, .. } => {
                self.walk_expr(base, conditional, current_fn);
                for arg in args {
                    self.walk_expr(&arg.value, conditional, current_fn);
                }
            }
            Expr::Call { func, args, span } => {
                if matches!(
                    ident_name(func).map(crate::semantic_lists::bare_name),
                    Some("quote" | "expression" | "substitute" | "bquote")
                ) {
                    return;
                }
                if self.s7_name(func, "method<-")
                    && let Some((generic, signature, value)) = direct_setter_arguments(args)
                {
                    self.walk_expr(value, conditional, current_fn);
                    self.record_registration(
                        func,
                        generic,
                        signature,
                        value,
                        span.end,
                        conditional,
                        current_fn,
                    );
                    return;
                }
                if let Some(callee) = ident_name(func) {
                    self.note_reachable_callee(callee, current_fn, span.end);
                    if crate::semantic_lists::bare_name(callee) == "do.call"
                        && let Some(first) = args.first()
                    {
                        match &first.value {
                            Expr::String(name, _) | Expr::Ident { name, .. } => {
                                self.note_reachable_callee(name, current_fn, span.end);
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(body) = unwrap_function_body(func) {
                    self.walk_stmts(body, conditional, current_fn);
                    for arg in args {
                        if let Some(arg_body) = unwrap_function_body(&arg.value) {
                            self.walk_stmts(arg_body, true, current_fn);
                        } else {
                            self.walk_expr(&arg.value, true, current_fn);
                        }
                    }
                    return;
                }
                self.walk_expr(func, conditional, current_fn);
                let sequential_block_call = matches!(
                    ident_name(func).map(crate::semantic_lists::bare_name),
                    Some("local" | "evalqOnLoad" | "on_load")
                );
                let non_invoking_wrapper = self.is_base_non_invoking_wrapper(func);
                let arg_cond = if sequential_block_call {
                    conditional
                } else {
                    true
                };
                for arg in args {
                    if !non_invoking_wrapper && let Expr::Ident { name, .. } = &arg.value {
                        self.note_reachable_callee(name, current_fn, span.end);
                    }
                    // A closure passed as a call argument may be invoked by the
                    // callee, except for base return/invisible wrappers.
                    if !non_invoking_wrapper
                        && let Some(arg_body) = unwrap_function_body(&arg.value)
                    {
                        self.walk_stmts(arg_body, true, current_fn);
                    } else {
                        self.walk_expr(&arg.value, arg_cond, current_fn);
                    }
                }
            }
            Expr::If {
                cond, then, else_, ..
            } => {
                self.walk_expr(cond, conditional, current_fn);
                self.walk_expr(then, true, current_fn);
                if let Some(else_) = else_ {
                    self.walk_expr(else_, true, current_fn);
                }
            }
            _ => {}
        }
    }
}

fn is_proven_non_function(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Null(_)
            | Expr::Logical(_, _)
            | Expr::Integer(_, _)
            | Expr::Double(_, _)
            | Expr::String(_, _)
            | Expr::Na(_, _)
    )
}

fn scan_fn_scope(owner: &str, params: &[Param], body: &[Stmt]) -> FnScopeFrame {
    let mut all_local_fns = FxSet::default();
    let mut shadowed_fns = FxSet::default();
    for param in params {
        let name = semantic_argument_name(&param.name);
        if !name.is_empty() && name != "..." {
            shadowed_fns.insert(name.to_string());
        }
    }
    fn scan_stmts(stmts: &[Stmt], all_local_fns: &mut FxSet<String>) {
        for stmt in stmts {
            match stmt {
                Stmt::Assign { target, value, .. } => {
                    if let Some(name) = ident_name(target)
                        && matches!(value, Expr::Function { .. })
                    {
                        let semantic = semantic_argument_name(name);
                        if !semantic.is_empty() {
                            all_local_fns.insert(semantic.to_string());
                        }
                    }
                }
                Stmt::Expr(Expr::Block { body, .. }) => {
                    scan_stmts(body, all_local_fns);
                }
                Stmt::Expr(Expr::BinOp {
                    op: BinOpKind::Assign,
                    lhs,
                    rhs,
                    ..
                }) => {
                    if let Some(name) = ident_name(lhs)
                        && matches!(rhs.as_ref(), Expr::Function { .. })
                    {
                        let semantic = semantic_argument_name(name);
                        if !semantic.is_empty() {
                            all_local_fns.insert(semantic.to_string());
                        }
                    }
                }
                Stmt::If { then, else_, .. } => {
                    scan_stmts(then, all_local_fns);
                    if let Some(else_) = else_ {
                        scan_stmts(else_, all_local_fns);
                    }
                }
                Stmt::For { body, .. } | Stmt::While { body, .. } => {
                    scan_stmts(body, all_local_fns);
                }
                _ => {}
            }
        }
    }
    scan_stmts(body, &mut all_local_fns);
    FnScopeFrame {
        owner: owner.to_string(),
        all_local_fns,
        defined_fns: FxSet::default(),
        shadowed_fns,
        local_classes: FxMap::default(),
        seen_calls: FxSet::default(),
    }
}

fn unwrap_function_body(expr: &Expr) -> Option<&[Stmt]> {
    match expr {
        Expr::Function { body, .. } => Some(body),
        Expr::Block { body, .. } if body.len() == 1 => match &body[0] {
            Stmt::Expr(inner) => unwrap_function_body(inner),
            _ => None,
        },
        _ => None,
    }
}

fn flatten_union(members: Vec<Class>, cap_as_any: bool) -> Option<Class> {
    let mut flat = Vec::new();
    let mut stack: Vec<Class> = members.into_iter().rev().collect();
    while let Some(member) = stack.pop() {
        match member {
            Class::Union(inner) => {
                for item in inner.into_iter().rev() {
                    stack.push(item);
                }
            }
            other => {
                if !flat.contains(&other) {
                    if flat.len() >= MAX_UNION_TERMS {
                        return cap_as_any.then_some(Class::Any);
                    }
                    flat.push(other);
                }
            }
        }
    }
    match flat.len() {
        0 => None,
        1 => flat.into_iter().next(),
        _ => Some(Class::Union(flat)),
    }
}

fn resolve_local_class(
    bindings: &FxMap<BindingKey, Class>,
    class: &Class,
    visited: &mut FxSet<BindingKey>,
    depth: usize,
) -> Class {
    if depth >= MAX_CLASS_DEPTH {
        return Class::Any;
    }
    match class {
        Class::Named {
            namespace, name, ..
        } => {
            let key = BindingKey {
                namespace: namespace.clone(),
                name: name.clone(),
            };
            if let Some(bound) = bindings.get(&key)
                && visited.insert(key.clone())
            {
                let resolved = resolve_local_class(bindings, bound, visited, depth + 1);
                visited.remove(&key);
                return resolved;
            }
            class.clone()
        }
        Class::Union(members) => {
            let resolved: Vec<Class> = members
                .iter()
                .map(|member| resolve_local_class(bindings, member, visited, depth + 1))
                .collect();
            flatten_union(resolved, true).unwrap_or(Class::Any)
        }
        other => other.clone(),
    }
}

fn operator_generic_symbol(expr: &Expr) -> Option<&str> {
    let raw = ident_name(expr)?;
    let bare = if let Some((pkg, member)) = crate::resolve::split_qualified(raw) {
        if pkg != "base" {
            return None;
        }
        semantic_argument_name(member)
    } else {
        semantic_argument_name(raw)
    };
    matches!(
        bare,
        "+" | "-"
            | "*"
            | "/"
            | "^"
            | "%%"
            | "%/%"
            | "=="
            | "!="
            | "<"
            | "<="
            | ">"
            | ">="
            | "&"
            | "|"
            | "!"
    )
    .then_some(bare)
}

/// Replacement calls match the setter's formals, including named arguments.
fn registration_arguments(args: &[Arg]) -> Option<(&Expr, &Expr)> {
    let matched = match_arguments(&["generic", "signature"], args);
    if args.len() != 2 || !matched.is_one_to_one() {
        return None;
    }
    Some((
        &args[matched.arg_for_param(0)?].value,
        &args[matched.arg_for_param(1)?].value,
    ))
}

/// Direct `S7::\`method<-\`(generic, signature, value)` calls match all three formals.
fn direct_setter_arguments(args: &[Arg]) -> Option<(&Expr, &Expr, &Expr)> {
    let matched = match_arguments(&["generic", "signature", "value"], args);
    if args.len() != 3 || !matched.is_one_to_one() {
        return None;
    }
    Some((
        &args[matched.arg_for_param(0)?].value,
        &args[matched.arg_for_param(1)?].value,
        &args[matched.arg_for_param(2)?].value,
    ))
}

fn s7_class_to_rtype(class: &Class) -> Option<RType> {
    match class {
        Class::Builtin(Mode::Null) => Some(RType::new(Mode::Null, Length::Zero)),
        Class::Builtin(mode) => Some(RType::new(*mode, Length::Unknown)),
        Class::Descriptor(ClassDescriptor::S3(name)) if name == "data.frame" => Some(
            RType::new(Mode::List, Length::Unknown).with_class(ClassVector::guard("data.frame")),
        ),
        Class::Descriptor(ClassDescriptor::S3(name) | ClassDescriptor::S7(name)) => {
            Some(RType::unknown().with_class(ClassVector::guard(name)))
        }
        Class::Union(members) if !members.is_empty() => {
            let mut mapped = members.iter().map(s7_class_to_rtype);
            let mut acc = mapped.next()??;
            for member in mapped {
                acc = acc.join(member?);
            }
            Some(acc)
        }
        Class::Any | Class::Missing | Class::Expression | Class::Named { .. } | Class::Union(_) => {
            None
        }
    }
}
