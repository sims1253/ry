//! S7 operator registrations are separate from S3's single-receiver methods.

use crate::infer::{match_arguments, semantic_argument_name};
use crate::*;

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
}

#[derive(Debug, Clone, PartialEq)]
struct Operator {
    symbol: String,
    signature: Vec<Class>,
    bare: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum MethodEvent {
    Add(Operator),
    Remove {
        symbol: String,
        signature: Vec<Class>,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Class {
    Any,
    Missing,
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
        for event in &other.events {
            self.events.push(event.clone());
            self.apply_event(event);
        }
    }

    fn apply_event(&mut self, event: &MethodEvent) {
        match event {
            MethodEvent::Add(operator) => {
                self.methods.push(operator.clone());
            }
            MethodEvent::Remove { symbol, signature } => {
                let classes = &self.classes;
                self.methods.retain(|existing| {
                    !(existing.symbol == *symbol
                        && signatures_equivalent(classes, &existing.signature, signature))
                });
            }
        }
    }

    pub(crate) fn active_deferred_registrars(
        &self,
        call_sites: &FxMap<String, Vec<crate::fn_table::CallSite>>,
        string_refs: &FxSet<String>,
    ) -> Vec<String> {
        let mut active: Vec<String> = self
            .deferred
            .keys()
            .filter(|fn_name| registrar_may_execute(fn_name, call_sites, string_refs))
            .cloned()
            .collect();
        active.sort();
        active
    }

    fn active_methods<'a>(
        &'a self,
        call_sites: &'a FxMap<String, Vec<crate::fn_table::CallSite>>,
        string_refs: &'a FxSet<String>,
    ) -> impl Iterator<Item = &'a Operator> + 'a {
        self.methods.iter().chain(
            self.deferred
                .iter()
                .filter(move |(fn_name, _)| registrar_may_execute(fn_name, call_sites, string_refs))
                .flat_map(|(_, ops)| ops.iter()),
        )
    }

    pub(crate) fn has_active_operator(
        &self,
        symbol: &str,
        call_sites: &FxMap<String, Vec<crate::fn_table::CallSite>>,
        string_refs: &FxSet<String>,
    ) -> bool {
        self.active_methods(call_sites, string_refs)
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

    fn matches(&self, class: &Class, operand: &RType, depth: usize) -> bool {
        if depth > 8 {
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
                // Imported/computed descriptors may name builtin or object
                // classes. The operator-level test still requires an object
                // operand before permitting dispatch.
                None => true,
            },
            Class::Union(members) => members
                .iter()
                .any(|member| self.matches(member, operand, depth + 1)),
        }
    }
}

fn registrar_may_execute(
    fn_name: &str,
    call_sites: &FxMap<String, Vec<crate::fn_table::CallSite>>,
    string_refs: &FxSet<String>,
) -> bool {
    string_refs.contains(fn_name)
        || call_sites.keys().any(|called| {
            semantic_argument_name(crate::semantic_lists::bare_name(called)) == fn_name
        })
}

fn resolve_for_compare<'a>(
    classes: &'a FxMap<BindingKey, Vec<Class>>,
    class: &'a Class,
) -> &'a Class {
    let mut current = class;
    for _ in 0..8 {
        let Class::Named {
            namespace,
            imported_from,
            name,
        } = current
        else {
            break;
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
            Some([single]) => current = single,
            _ => break,
        }
    }
    current
}

fn classes_equivalent(
    classes: &FxMap<BindingKey, Vec<Class>>,
    left: &Class,
    right: &Class,
) -> bool {
    let left = resolve_for_compare(classes, left);
    let right = resolve_for_compare(classes, right);
    match (left, right) {
        (Class::Union(a), Class::Union(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| classes_equivalent(classes, x, y))
        }
        _ => left == right,
    }
}

fn signatures_equivalent(
    classes: &FxMap<BindingKey, Vec<Class>>,
    left: &[Class],
    right: &[Class],
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| classes_equivalent(classes, a, b))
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

fn is_dispatchable_object(ty: &RType) -> bool {
    !ty.class.is_classless()
        || ty.class.storage_proxy
        || (ty.mode == Mode::Union && ty.members.as_ref().is_none_or(|m| m.is_empty()))
}

impl Checker {
    pub(crate) fn s7_has_active_operator(&self, symbol: &str) -> bool {
        self.fn_table.s7_operators.has_active_operator(
            symbol,
            &self.fn_table.call_sites,
            &self.fn_table.r6.installers.string_refs,
        )
    }

    pub(crate) fn s7_operator_may_dispatch(&self, symbol: &str, operands: &[&RType]) -> bool {
        // Check object eligibility and signature compatibility on the same
        // concrete union member tuple so a classless union wrapper neither
        // hides a classed member nor pairs an unrelated object with a classless
        // builtin member.
        match operands {
            [single] => {
                let mut members = Vec::new();
                expand_union(single, &mut members);
                members.into_iter().any(|operand| {
                    is_dispatchable_object(operand) && self.s7_concrete_matches(symbol, &[operand])
                })
            }
            [left, right] => {
                let mut left_members = Vec::new();
                let mut right_members = Vec::new();
                expand_union(left, &mut left_members);
                expand_union(right, &mut right_members);
                left_members.iter().any(|l| {
                    right_members.iter().any(|r| {
                        (is_dispatchable_object(l) || is_dispatchable_object(r))
                            && self.s7_concrete_matches(symbol, &[l, r])
                    })
                })
            }
            _ => false,
        }
    }

    fn s7_concrete_matches(&self, symbol: &str, operands: &[&RType]) -> bool {
        self.fn_table
            .s7_operators
            .active_methods(
                &self.fn_table.call_sites,
                &self.fn_table.r6.installers.string_refs,
            )
            .any(|method| {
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
                        .all(|(class, operand)| {
                            self.fn_table.s7_operators.matches(class, operand, 0)
                        })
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
    fn s7_name(&self, expr: &Expr, wanted: &str) -> bool {
        let Some(raw) = ident_name(expr) else {
            return false;
        };
        if let Some((package, member)) = crate::resolve::split_qualified(raw) {
            return package == "S7" && semantic_argument_name(member) == wanted;
        }
        let name = semantic_argument_name(raw);
        // Replacement assignment `method(...) <- fn` calls `method<-`.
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
            // `new_S3_class(c("ordered", "factor"))` registers on the leaf class.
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
            ("class_expression", Mode::Language),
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
                Class::Builtin(Mode::Language),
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

    fn record_registration(
        &mut self,
        func: &Expr,
        generic: &Expr,
        signature: &Expr,
        value: &Expr,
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
        };
        if let Some(fn_name) = current_fn {
            self.inventory
                .deferred
                .entry(fn_name.to_string())
                .or_default()
                .push(operator);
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
        match stmt {
            Stmt::Assign { target, value, .. } => {
                let value = match value {
                    Expr::BinOp {
                        op: BinOpKind::SuperAssign,
                        rhs,
                        ..
                    } => rhs.as_ref(),
                    other => other,
                };
                self.walk_assignment(target, value, conditional, current_fn);
            }
            Stmt::FunctionDef { .. } => {
                // Standalone unnamed function literal statement is never called.
            }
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
            self.record_registration(func, generic, signature, value, conditional, current_fn);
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
        match expr {
            Expr::Block { body, .. } => self.walk_stmts(body, conditional, current_fn),
            Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                rhs,
                ..
            } => self.walk_assignment(lhs, rhs, conditional, current_fn),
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
            Expr::Call { func, args, .. } => {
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
                        conditional,
                        current_fn,
                    );
                    return;
                }
                // Immediately invoked function expression `(function() { ... })()`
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
            Expr::Function { body, .. } => {
                // Anonymous function passed as an argument to a call (e.g. lapply).
                if conditional || current_fn.is_some() {
                    self.walk_stmts(body, true, current_fn);
                }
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
