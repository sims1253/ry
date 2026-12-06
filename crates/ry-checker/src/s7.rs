//! S7 operator registrations are separate from S3's single-receiver methods.

use crate::infer::{match_arguments, semantic_argument_name};
use crate::*;
use std::collections::VecDeque;

const MAX_CLASS_DEPTH: usize = 8;
const MAX_EXPANDED_TUPLES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClassDescriptor {
    S3(String),
    S7(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BindingKey {
    namespace: Option<String>,
    name: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct S7Operators {
    classes: FxMap<BindingKey, Vec<Class>>,
    events: Vec<MethodEvent>,
    methods: Vec<Operator>,
    deferred: FxMap<String, Vec<Operator>>,
    /// Function names invoked or passed as values from executable top-level /
    /// `.onLoad` / `.onAttach` sites (excluding quoted expressions and uncalled
    /// function bodies).
    root_calls: FxSet<String>,
    /// Directed call/reference edges from a named function body to callees.
    fn_calls: FxMap<String, FxSet<String>>,
}

#[derive(Debug, Clone, PartialEq)]
struct Operator {
    symbol: String,
    signature: Vec<Class>,
    bare: bool,
    added_in: String,
    /// When unconditionally removed later in source order, records the
    /// `(file, byte_offset)` where removal occurs so earlier top-level uses in
    /// that file stay active while later uses see the removal.
    active_until: Option<(String, usize)>,
}

#[derive(Debug, Clone, PartialEq)]
enum MethodEvent {
    Add(Operator),
    Remove {
        symbol: String,
        signature: Vec<Class>,
        file: String,
        offset: usize,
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
    pub(crate) fn extend(&mut self, other: &Self) {
        for (binding, descriptors) in &other.classes {
            self.classes
                .entry(binding.clone())
                .or_default()
                .extend(descriptors.iter().cloned());
        }
        for (fn_name, ops) in &other.deferred {
            self.deferred
                .entry(fn_name.clone())
                .or_default()
                .extend(ops.iter().cloned());
        }
        self.root_calls.extend(other.root_calls.iter().cloned());
        for (caller, callees) in &other.fn_calls {
            self.fn_calls
                .entry(caller.clone())
                .or_default()
                .extend(callees.iter().cloned());
        }
        for event in &other.events {
            self.events.push(event.clone());
            self.apply_event(event);
        }
    }

    fn apply_event(&mut self, event: &MethodEvent) {
        match event {
            MethodEvent::Add(operator) => {
                for tuple in expand_signature_tuples(&self.classes, &operator.signature) {
                    self.methods.push(Operator {
                        symbol: operator.symbol.clone(),
                        signature: tuple,
                        bare: operator.bare,
                        added_in: operator.added_in.clone(),
                        active_until: None,
                    });
                }
            }
            MethodEvent::Remove {
                symbol,
                signature,
                file,
                offset,
            } => {
                let removed_tuples = expand_signature_tuples(&self.classes, signature);
                for existing in &mut self.methods {
                    if existing.active_until.is_none()
                        && existing.symbol == *symbol
                        && removed_tuples.iter().any(|removed| {
                            signatures_equivalent(&self.classes, &existing.signature, removed, 0)
                        })
                    {
                        existing.active_until = Some((file.clone(), *offset));
                    }
                }
            }
        }
    }

    fn reachable_deferred(&self) -> FxSet<&str> {
        let mut visited: FxSet<&str> = FxSet::default();
        if self.deferred.is_empty() {
            return visited;
        }
        let mut queue: VecDeque<&str> = self.root_calls.iter().map(String::as_str).collect();
        while let Some(name) = queue.pop_front() {
            if !visited.insert(name) {
                continue;
            }
            if let Some(callees) = self.fn_calls.get(name) {
                for callee in callees {
                    if !visited.contains(callee.as_str()) {
                        queue.push_back(callee.as_str());
                    }
                }
            }
        }
        visited
    }

    fn active_methods_at<'a>(
        &'a self,
        path: &'a str,
        span: Span,
        at_top_level: bool,
    ) -> Vec<&'a Operator> {
        let mut active: Vec<&'a Operator> = self
            .methods
            .iter()
            .filter(|op| operator_active_at(op, path, span, at_top_level))
            .collect();
        if !self.deferred.is_empty() {
            let reachable = self.reachable_deferred();
            for (fn_name, ops) in &self.deferred {
                if reachable.contains(fn_name.as_str()) {
                    active.extend(ops.iter());
                }
            }
        }
        active
    }

    pub(crate) fn has_active_operator(
        &self,
        symbol: &str,
        path: &str,
        span: Span,
        at_top_level: bool,
    ) -> bool {
        self.active_methods_at(path, span, at_top_level)
            .into_iter()
            .any(|method| method.symbol == symbol)
    }

    fn resolve_named<'a>(
        &'a self,
        namespace: &Option<String>,
        imported_from: &Option<String>,
        name: &str,
    ) -> Option<&'a [Class]> {
        let own = BindingKey {
            namespace: namespace.clone(),
            name: name.to_string(),
        };
        if let Some(found) = self.classes.get(&own) {
            return Some(found.as_slice());
        }
        if let Some(pkg) = imported_from {
            let imported = BindingKey {
                namespace: Some(pkg.clone()),
                name: name.to_string(),
            };
            if let Some(found) = self.classes.get(&imported) {
                return Some(found.as_slice());
            }
        }
        None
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
        if operand.class.is_unknown() || operand.class.guarded || operand.class.storage_proxy {
            return true;
        }
        match class {
            Class::Any => true,
            Class::Missing => false,
            Class::Expression => operand.mode.is_unknown(),
            Class::Builtin(mode) => {
                if operand.class.is_classless() {
                    operand.mode.is_unknown() || operand.mode == *mode
                } else {
                    operand.class.contains(&mode.to_string())
                }
            }
            Class::Descriptor(ClassDescriptor::S3(name)) => operand.class.contains(name),
            Class::Descriptor(ClassDescriptor::S7(name)) => {
                operand.class.contains("S7_object") && operand.class.contains(name)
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
}

fn operator_active_at(op: &Operator, path: &str, span: Span, at_top_level: bool) -> bool {
    let Some((rem_file, rem_offset)) = &op.active_until else {
        return true;
    };
    if !at_top_level {
        return false;
    }
    if path == rem_file {
        span.start < *rem_offset
    } else {
        path == op.added_in && op.added_in != *rem_file
    }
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
    let own = BindingKey {
        namespace: namespace.clone(),
        name: name.clone(),
    };
    let found = classes.get(&own).or_else(|| {
        imported_from.as_ref().and_then(|pkg| {
            classes.get(&BindingKey {
                namespace: Some(pkg.clone()),
                name: name.clone(),
            })
        })
    });
    match found.map(Vec::as_slice) {
        Some([single]) => Some(single),
        _ => None,
    }
}

fn expand_class_alternatives(
    classes: &FxMap<BindingKey, Vec<Class>>,
    class: &Class,
    depth: usize,
    out: &mut Vec<Class>,
) {
    if depth >= MAX_CLASS_DEPTH || out.len() >= MAX_EXPANDED_TUPLES {
        out.push(class.clone());
        return;
    }
    match class {
        Class::Union(members) => {
            for member in members {
                if out.len() >= MAX_EXPANDED_TUPLES {
                    break;
                }
                expand_class_alternatives(classes, member, depth + 1, out);
            }
        }
        Class::Named { .. } => {
            if let Some(resolved) = resolve_single_binding(classes, class) {
                expand_class_alternatives(classes, resolved, depth + 1, out);
            } else {
                out.push(class.clone());
            }
        }
        other => out.push(other.clone()),
    }
}

fn expand_signature_tuples(
    classes: &FxMap<BindingKey, Vec<Class>>,
    signature: &[Class],
) -> Vec<Vec<Class>> {
    let mut tuples: Vec<Vec<Class>> = vec![Vec::with_capacity(signature.len())];
    for slot in signature {
        let mut alts = Vec::new();
        expand_class_alternatives(classes, slot, 0, &mut alts);
        if alts.is_empty() {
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
        && let Some(members) = ty.members.as_ref().filter(|m| !m.is_empty())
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
    if ty.class.is_unknown()
        || ty.class.guarded
        || ty.class.storage_proxy
        || (ty.mode == Mode::Union && ty.members.as_ref().is_none_or(|m| m.is_empty()))
    {
        return true;
    }
    if ty.class.is_classless() {
        return false;
    }
    if ty.class.contains("S7_object") {
        return true;
    }
    if any_unresolved_s3 {
        return true;
    }
    bridged_s3.iter().any(|cls| ty.class.contains(cls))
}

impl Checker {
    pub(crate) fn s7_has_active_operator(&self, symbol: &str, span: Span) -> bool {
        self.fn_table.s7_operators.has_active_operator(
            symbol,
            &self.path,
            span,
            self.enclosing_formals.is_empty(),
        )
    }

    pub(crate) fn s7_operator_may_dispatch(
        &self,
        symbol: &str,
        operands: &[&RType],
        span: Span,
    ) -> bool {
        let active = self.fn_table.s7_operators.active_methods_at(
            &self.path,
            span,
            self.enclosing_formals.is_empty(),
        );
        if active.is_empty() {
            return false;
        }
        let (bridged_s3, any_unresolved_s3) =
            self.fn_table.s7_operators.collect_s3_bridges(&active);
        // Check S7 bridge eligibility and signature compatibility on the same
        // concrete union member tuple so neither classless operands nor
        // unbridged S3 classes suppress RY040.
        match operands {
            [single] => {
                let mut members = Vec::new();
                expand_union(single, &mut members);
                members.into_iter().any(|operand| {
                    operand_may_have_s7_bridge(operand, &bridged_s3, any_unresolved_s3)
                        && self.s7_concrete_matches(&active, symbol, &[operand])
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
                            && self.s7_concrete_matches(&active, symbol, &[l, r])
                    })
                })
            }
            _ => false,
        }
    }

    fn s7_concrete_matches(&self, active: &[&Operator], symbol: &str, operands: &[&RType]) -> bool {
        active.iter().any(|method| {
            method.symbol == symbol
                && (!method.bare || !self.fn_table.known_vars.contains("method<-"))
                && (method.signature.len() == operands.len()
                    || (operands.len() == 1
                        && matches!(symbol, "+" | "-")
                        && matches!(method.signature.as_slice(), [_, Class::Missing])))
                && method
                    .signature
                    .iter()
                    .zip(operands)
                    .all(|(class, operand)| self.fn_table.s7_operators.matches(class, operand, 0))
        })
    }

    pub(crate) fn collect_s7_operators(&mut self, stmts: &[Stmt]) {
        let (attached, _) = self.collect_raw_attachments(stmts);
        let mut collector = S7Collector {
            checker: self,
            attached,
            inventory: S7Operators::default(),
        };
        collector.walk_stmts(stmts, false, None);
        let inventory = collector.inventory;
        Arc::make_mut(&mut self.fn_table)
            .s7_operators
            .extend(&inventory);
    }
}

struct S7Collector<'a> {
    checker: &'a Checker,
    attached: Vec<String>,
    inventory: S7Operators,
}

impl S7Collector<'_> {
    fn note_reachable_callee(&mut self, callee: &str, current_fn: Option<&str>) {
        let bare = semantic_argument_name(crate::semantic_lists::bare_name(callee));
        if bare.is_empty() {
            return;
        }
        if let Some(caller) = current_fn {
            self.inventory
                .fn_calls
                .entry(caller.to_string())
                .or_default()
                .insert(bare.to_string());
        } else {
            self.inventory.root_calls.insert(bare.to_string());
        }
    }

    fn s7_name(&self, expr: &Expr, wanted: &str) -> bool {
        let Some(raw) = ident_name(expr) else {
            return false;
        };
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
                    .imported_from
                    .get(name)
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
                || self
                    .checker
                    .package_facts
                    .pre_attached
                    .iter()
                    .any(|pkg| pkg == "S7")
                || self.checker.bare_loaded.contains("S7")
                || self.attached.iter().any(|pkg| pkg == "S7"))
    }

    fn class_constructor(&self, expr: &Expr) -> Option<Class> {
        let Expr::Call { func, args, .. } = expr else {
            return None;
        };
        if self.s7_name(func, "new_union") {
            let members = args
                .iter()
                .map(|arg| self.descriptor(&arg.value))
                .collect::<Option<Vec<_>>>()?;
            return (!members.is_empty()).then_some(Class::Union(members));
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
        if self.s7_name(expr, "class_any") {
            return Some(Class::Any);
        }
        if self.s7_name(expr, "class_missing") {
            return Some(Class::Missing);
        }
        if self.s7_name(expr, "class_expression") {
            return Some(Class::Expression);
        }
        if matches!(expr, Expr::Null(_)) {
            return Some(Class::Builtin(Mode::Null));
        }
        for (name, mode) in [
            ("class_logical", Mode::Logical),
            ("class_integer", Mode::Integer),
            ("class_double", Mode::Double),
            ("class_character", Mode::Character),
            ("class_complex", Mode::Complex),
            ("class_raw", Mode::Raw),
            ("class_list", Mode::List),
            ("class_function", Mode::Function),
            ("class_environment", Mode::Environment),
            ("class_call", Mode::Language),
            ("class_name", Mode::Language),
            ("class_language", Mode::Language),
        ] {
            if self.s7_name(expr, name) {
                return Some(Class::Builtin(mode));
            }
        }
        if self.s7_name(expr, "class_numeric") {
            return Some(Class::Union(vec![
                Class::Builtin(Mode::Integer),
                Class::Builtin(Mode::Double),
            ]));
        }
        if self.s7_name(expr, "class_atomic") {
            return Some(Class::Union(vec![
                Class::Builtin(Mode::Logical),
                Class::Builtin(Mode::Integer),
                Class::Builtin(Mode::Double),
                Class::Builtin(Mode::Complex),
                Class::Builtin(Mode::Character),
                Class::Builtin(Mode::Raw),
            ]));
        }
        if self.s7_name(expr, "class_vector") {
            return Some(Class::Union(vec![
                Class::Builtin(Mode::Logical),
                Class::Builtin(Mode::Integer),
                Class::Builtin(Mode::Double),
                Class::Builtin(Mode::Complex),
                Class::Builtin(Mode::Character),
                Class::Builtin(Mode::Raw),
                Class::Builtin(Mode::List),
                Class::Expression,
            ]));
        }
        for (name, s3_class) in [
            ("class_data.frame", "data.frame"),
            ("class_Date", "Date"),
            ("class_POSIXct", "POSIXct"),
            ("class_POSIXlt", "POSIXlt"),
            ("class_POSIXt", "POSIXt"),
            ("class_factor", "factor"),
            ("class_formula", "formula"),
        ] {
            if self.s7_name(expr, name) {
                return Some(Class::Descriptor(ClassDescriptor::S3(s3_class.into())));
            }
        }
        None
    }

    fn descriptor(&self, expr: &Expr) -> Option<Class> {
        if let Some(builtin) = self.builtin_class(expr) {
            return Some(builtin);
        }
        if let Some(constructed) = self.class_constructor(expr) {
            return Some(constructed);
        }
        if let Expr::BinOp {
            op: BinOpKind::Or,
            lhs,
            rhs,
            ..
        } = expr
        {
            return Some(Class::Union(vec![
                self.descriptor(lhs)?,
                self.descriptor(rhs)?,
            ]));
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
                    .map(|arg| self.descriptor(&arg.value))
                    .collect::<Option<Vec<_>>>()
            }
            other => self.descriptor(other).map(|class| vec![class]),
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
            if !conditional && current_fn.is_none() {
                let event = MethodEvent::Remove {
                    symbol: symbol.into(),
                    signature,
                    file: self.checker.path.clone(),
                    offset: site_offset,
                };
                self.inventory.events.push(event.clone());
                self.inventory.apply_event(&event);
            }
            return;
        }
        let operator = Operator {
            symbol: symbol.into(),
            signature,
            bare: ident_name(func).is_some_and(|name| !name.contains("::")),
            added_in: self.checker.path.clone(),
            active_until: None,
        };
        if let Some(fn_name) = current_fn {
            for tuple in expand_signature_tuples(&self.inventory.classes, &operator.signature) {
                self.inventory
                    .deferred
                    .entry(fn_name.to_string())
                    .or_default()
                    .push(Operator {
                        symbol: operator.symbol.clone(),
                        signature: tuple,
                        bare: operator.bare,
                        added_in: operator.added_in.clone(),
                        active_until: None,
                    });
            }
        } else {
            let event = MethodEvent::Add(operator);
            self.inventory.events.push(event.clone());
            self.inventory.apply_event(&event);
        }
    }

    fn record_class_binding(&mut self, target: &Expr, value: &Expr) {
        let Some(binding) = ident_name(target) else {
            return;
        };
        let Some(class) = self
            .class_constructor(value)
            .or_else(|| self.builtin_class(value))
            .or_else(|| match value {
                Expr::BinOp {
                    op: BinOpKind::Or, ..
                } => self.descriptor(value),
                _ => None,
            })
        else {
            return;
        };
        let key = BindingKey {
            namespace: self.checker.namespace.clone(),
            name: semantic_argument_name(binding).into(),
        };
        self.inventory.classes.entry(key).or_default().push(class);
    }

    fn walk_stmts(&mut self, stmts: &[Stmt], conditional: bool, current_fn: Option<&str>) {
        for stmt in stmts {
            self.walk_stmt(stmt, conditional, current_fn);
        }
    }

    fn walk_stmt(&mut self, stmt: &Stmt, conditional: bool, current_fn: Option<&str>) {
        ry_core::stack::grow(|| self.walk_stmt_inner(stmt, conditional, current_fn));
    }

    fn walk_stmt_inner(&mut self, stmt: &Stmt, conditional: bool, current_fn: Option<&str>) {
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
                self.walk_assignment(target, value, span.start, conditional, current_fn);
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
        target: &Expr,
        value: &Expr,
        site_offset: usize,
        conditional: bool,
        current_fn: Option<&str>,
    ) {
        if current_fn.is_none() {
            self.record_class_binding(target, value);
        }
        if let Expr::Call { func, args, .. } = target
            && self.s7_name(func, "method")
            && let Some((generic, signature)) = registration_arguments(args)
        {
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
        if let (Some(name), Expr::Function { body, .. }) = (ident_name(target), value) {
            let semantic = semantic_argument_name(name);
            if current_fn.is_none() && matches!(semantic, ".onLoad" | ".onAttach") {
                self.walk_stmts(body, false, None);
            } else {
                let owner = current_fn.unwrap_or(semantic);
                self.walk_stmts(body, true, Some(owner));
            }
            return;
        }
        self.walk_expr(target, conditional, current_fn);
        self.walk_expr(value, conditional, current_fn);
    }

    fn walk_expr(&mut self, expr: &Expr, conditional: bool, current_fn: Option<&str>) {
        ry_core::stack::grow(|| self.walk_expr_inner(expr, conditional, current_fn));
    }

    fn walk_expr_inner(&mut self, expr: &Expr, conditional: bool, current_fn: Option<&str>) {
        match expr {
            Expr::Block { body, .. } => self.walk_stmts(body, conditional, current_fn),
            Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                rhs,
                span,
            } => self.walk_assignment(lhs, rhs, span.start, conditional, current_fn),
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
                    self.record_registration(
                        func,
                        generic,
                        signature,
                        value,
                        span.start,
                        conditional,
                        current_fn,
                    );
                    return;
                }
                if let Some(callee) = ident_name(func) {
                    self.note_reachable_callee(callee, current_fn);
                    if crate::semantic_lists::bare_name(callee) == "do.call"
                        && let Some(first) = args.first()
                    {
                        match &first.value {
                            Expr::String(name, _) | Expr::Ident { name, .. } => {
                                self.note_reachable_callee(name, current_fn);
                            }
                            _ => {}
                        }
                    }
                }
                if let Expr::Function { body, .. } = func.as_ref() {
                    self.walk_stmts(body, conditional, current_fn);
                    for arg in args {
                        self.walk_expr(&arg.value, true, current_fn);
                    }
                    return;
                }
                self.walk_expr(func, conditional, current_fn);
                let sequential_block_call = matches!(
                    ident_name(func).map(crate::semantic_lists::bare_name),
                    Some("local" | "evalqOnLoad" | "on_load")
                );
                let arg_cond = if sequential_block_call {
                    conditional
                } else {
                    true
                };
                for arg in args {
                    if let Expr::Ident { name, .. } = &arg.value {
                        self.note_reachable_callee(name, current_fn);
                    }
                    self.walk_expr(&arg.value, arg_cond, current_fn);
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
            Expr::Function { body, .. } if conditional || current_fn.is_some() => {
                self.walk_stmts(body, true, current_fn);
            }
            _ => {}
        }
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
