use super::data_frame::{
    is_single_column_list_element, is_synthesized_list_slot_name, mangle_schema_names,
};
use super::*;
use crate::resolve::SpecialCallProvenance;

impl Checker {
    /// The class-constructor stage of `infer_call`: `structure(x, class =
    /// ...)`, `factor(x)`, and S4 `new("Class", ...)` attach a class to a
    /// payload value.
    pub(crate) fn infer_class_constructor_call(
        &mut self,
        original_name: &str,
        original_callee: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        // `structure(x, class = "...")` is R's class constructor. We
        // model only the common literal forms:
        //   * `class = "foo"` attaches a single class.
        //   * `class = c("a", "b", ...)` attaches a class vector.
        // Non-literal or unparseable forms fall through to opaque
        // inference with `ClassVector::unknown()` so RY050 stays quiet.
        if lookup_name == "structure" {
            match self.structure_provenance(original_name, original_callee, semantic_name, scope) {
                SpecialCallProvenance::Proven => {
                    return Some(self.infer_structure_call(args, scope));
                }
                SpecialCallProvenance::Ordinary => {}
                // Do not borrow base-stub payload facts or force quoted
                // arguments.
                SpecialCallProvenance::Unknown | SpecialCallProvenance::AmbientUncertainty => {
                    return Some(RType::unknown());
                }
            }
        }
        if matches!(lookup_name, "factor" | "new") {
            let package = if lookup_name == "factor" {
                "base"
            } else {
                "methods"
            };
            match self.special_call_provenance(
                original_name,
                original_callee,
                semantic_name,
                lookup_name,
                package,
                scope,
            ) {
                SpecialCallProvenance::Proven => {}
                SpecialCallProvenance::Ordinary => return None,
                SpecialCallProvenance::Unknown | SpecialCallProvenance::AmbientUncertainty => {
                    return Some(Self::infer_unknown_constructor(scope));
                }
            }
        }
        // `factor(x)` returns an integer vector with class "factor".
        // (And often also "ordered" if `ordered = TRUE`, but we keep v1
        // to the base case.)
        if lookup_name == "factor" {
            // Infer args so unbound-variable diagnostics still fire.
            self.infer_args_for_diagnostics(args, scope);
            return Some(
                RType::new(Mode::Integer, Length::Unknown)
                    .with_class(ClassVector::single("factor")),
            );
        }
        if lookup_name == "new" {
            return Some(self.infer_methods_new(args, scope));
        }
        None
    }

    fn infer_unknown_constructor(scope: &mut Scope) -> RType {
        scope.invalidate_unknown_effects();
        RType::unknown()
    }

    fn infer_methods_new(&mut self, args: &[Arg], scope: &mut Scope) -> RType {
        let matched = match_argument_names(
            &["Class", "..."],
            args.iter().map(|arg| arg.name.as_deref()),
        );
        let Some(class_index) = matched.arg_for_param(0) else {
            return Self::infer_unknown_constructor(scope);
        };
        let exact = args
            .iter()
            .filter(|arg| arg.name.as_deref() == Some("Class"))
            .count();
        let partial = args
            .iter()
            .filter(|arg| {
                arg.name
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && "Class".starts_with(name))
            })
            .count();
        if exact > 1
            || (exact == 0 && partial > 1)
            || args.iter().any(|arg| {
                matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
                    || matches!(&arg.value, Expr::Unknown(_) | Expr::Missing(_))
            })
        {
            return Self::infer_unknown_constructor(scope);
        }
        // Class is forced before initialization. Retain the existing dots
        // traversal until initializer laziness has a complete effect model.
        self.infer(&args[class_index].value, scope);
        for (index, argument) in args.iter().enumerate() {
            if index != class_index {
                self.infer(&argument.value, scope);
            }
        }
        match &args[class_index].value {
            Expr::String(class, _)
                if !class.is_empty()
                    && !crate::semantic_lists::PLAIN_NEW_CLASSES.contains(&class.as_str()) =>
            {
                // S3 dispatch and `inherits()` also see an S4 instance's
                // superclasses, which its class attribute does not list.
                if self.s4_class_chain(class, scope).is_none() {
                    return RType::unknown().with_class(ClassVector::guard(class));
                }
                let label = format!("new(\"{class}\")");
                self.check_s4_new_slots(class, &label, args, Some(class_index), scope);
                // An unnamed argument passes an instance whose attributes
                // the result keeps, and `.Object` may replace the object.
                let seeded = args.iter().enumerate().any(|(index, argument)| {
                    index != class_index
                        && (argument.name.is_none() || super::s4_slots::replaces_object(argument))
                });
                let class_vector = if seeded {
                    ClassVector::guard(class)
                } else {
                    ClassVector::s4_instance(class)
                };
                RType::unknown().with_class(class_vector)
            }
            _ => RType::unknown(),
        }
    }

    /// Preserve the `.Data` payload under a literal class attachment. Match
    /// the real formal before inspecting attributes, so an opaque payload
    /// cannot be replaced by a later positional argument.
    pub(crate) fn infer_structure_call(&mut self, args: &[Arg], scope: &mut Scope) -> RType {
        let matched = match_argument_names(
            &[".Data", "..."],
            args.iter().map(|arg| arg.name.as_deref()),
        );
        let Some(payload) = matched.arg_for_param(0) else {
            self.infer_args_for_diagnostics(args, scope);
            return RType::unknown();
        };
        let exact_payloads = args
            .iter()
            .filter(|arg| arg.name.as_deref() == Some(".Data"))
            .count();
        let partial_payloads = args
            .iter()
            .filter(|arg| {
                arg.name
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && ".Data".starts_with(name))
            })
            .count();
        // The matcher tolerates duplicate names for ordinary diagnostics;
        // constructor facts must not pick one side of an invalid binding.
        if exact_payloads > 1
            || (exact_payloads == 0 && partial_payloads > 1)
            || args.iter().enumerate().any(|(index, arg)| {
                matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
                    || matches!(&arg.value, Expr::Unknown(_) | Expr::Missing(_))
                    || (index != payload && arg.name.is_none())
            })
        {
            self.infer_args_for_diagnostics(args, scope);
            return RType::unknown();
        }
        // R forces .Data before constructing list(...), even when its named
        // actual occurs after attributes in source order.
        let mut base_type = self.infer(&args[payload].value, scope);
        // New attributes may add what `@` reads on an S4 instance.
        base_type.class.s4_instance = None;
        if base_type.mode == Mode::Null {
            return RType::unknown();
        }
        let mut class_literal = None;
        let mut clear_class = false;
        let mut repeated_class = false;
        for (index, arg) in args.iter().enumerate() {
            if index == payload {
                continue;
            }
            match arg.name.as_deref() {
                Some("names" | ".Names" | "dimnames" | ".Dimnames") => base_type.columns = None,
                Some("class") => {
                    repeated_class |= class_literal.is_some();
                    // Resolve c before evaluating this argument can change
                    // the scope, but after earlier attributes have run.
                    class_literal = Some(self.structure_class_literal(&arg.value, scope));
                    clear_class = matches!(&arg.value, Expr::Null(_));
                }
                _ => {}
            }
            self.infer(&arg.value, scope);
        }
        if repeated_class {
            return RType::unknown();
        }
        if clear_class {
            return base_type.with_class(ClassVector::empty());
        }
        if let Some(class_literal) = class_literal {
            let class = match class_literal {
                ClassLiteral::Single(name) => ClassVector::single(&name),
                ClassLiteral::Multi(names) => {
                    let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
                    ClassVector::from_slice(&refs)
                }
                ClassLiteral::Unknown => ClassVector::unknown(),
            };
            if class.contains("factor") && base_type.mode == Mode::Double {
                base_type.mode = Mode::Integer;
            }
            return base_type.with_class(class);
        }
        base_type
    }

    pub(crate) fn structure_class_literal(&self, expr: &Expr, scope: &Scope) -> ClassLiteral {
        let Expr::Call { func, args, .. } = expr else {
            return parse_class_literal(expr);
        };
        let Some(name) = ident_name(func) else {
            return ClassLiteral::Unknown;
        };
        if crate::semantic_lists::bare_name(name) != "c"
            || !self.resolves_to_base(name, scope)
            || self.structure_namespace_unavailable(name, scope)
            || self.structure_bare_callee_unavailable(name, scope)
            || args.iter().any(|arg| arg.name.is_some())
        {
            return ClassLiteral::Unknown;
        }
        let names: Option<Vec<_>> = args
            .iter()
            .map(|arg| match &arg.value {
                Expr::String(name, _) => Some(name.clone()),
                _ => None,
            })
            .collect();
        match names {
            Some(names) if !names.is_empty() => ClassLiteral::Multi(names),
            _ => ClassLiteral::Unknown,
        }
    }

    /// Whether `structure` is base's class constructor. Unlike
    /// [`Self::special_call_provenance`], a parameter or another binding
    /// that hides base leaves the call on the ordinary path.
    fn structure_provenance(
        &self,
        original_name: &str,
        original_callee: &Expr,
        semantic_name: &str,
        scope: &Scope,
    ) -> SpecialCallProvenance {
        // Spelling aliases and an unavailable namespace do not prove which
        // function object was captured.
        if original_name != semantic_name
            || (matches!(original_callee, Expr::String(_, _)) && semantic_name.contains("::"))
            || self.structure_namespace_unavailable(semantic_name, scope)
        {
            return SpecialCallProvenance::Unknown;
        }
        if ry_typeshed::has_user_stub(&self.user_stubs, "base")
            || !self.resolves_to_base_lenient(semantic_name, scope)
        {
            return SpecialCallProvenance::Ordinary;
        }
        // An unproven binding or search path may supply another callable.
        if self.resolves_to_base(semantic_name, scope)
            && !self.structure_bare_callee_unavailable(semantic_name, scope)
        {
            SpecialCallProvenance::Proven
        } else {
            SpecialCallProvenance::Unknown
        }
    }

    fn structure_bare_callee_unavailable(&self, name: &str, scope: &Scope) -> bool {
        if name.contains("::") {
            return false;
        }
        // Pooled names can denote callable values without a function-table
        // entry. Require an unshadowed spelling, including backticks and any
        // undecoded escapes, rather than assume that such values are data.
        scope.data_mask_unknown
            || self.literal_bindings_may_be_shadowed(
                [name, format!("`{name}`").as_str()],
                &HashSet::new(),
                scope,
            )
    }

    fn structure_namespace_unavailable(&self, name: &str, scope: &Scope) -> bool {
        crate::semantic_lists::is_base_qualified(name)
            && self.literal_bindings_may_be_shadowed(
                ["::", "`::`", ":::", "`:::`"],
                &HashSet::new(),
                scope,
            )
    }

    /// The read-only half of [`Self::infer_class_constructor_call`]:
    /// whether this direct call provably attaches a *known* class to its
    /// result, and therefore establishes that S3/S4 method dispatch can
    /// replace what the base function would have computed. Consumers are
    /// applicability gates that run before operand inference collapses
    /// the call to a type (RY107's dispatch boundary); they cannot invoke
    /// the constructor stage itself, which infers arguments and mutates
    /// the scope, so this predicate mirrors that stage's resolution gates
    /// and argument-shape guards with a conservative bias: every case it
    /// cannot decide reads as "not established" and leaves the caller's
    /// default heuristic in force.
    pub(crate) fn class_constructor_call_establishes_dispatch(
        &self,
        original_name: &str,
        original_callee: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) -> bool {
        if lookup_name == "structure" {
            return matches!(
                self.structure_provenance(original_name, original_callee, semantic_name, scope),
                SpecialCallProvenance::Proven
            ) && self.structure_args_attach_known_class(args, scope);
        }
        if matches!(lookup_name, "factor" | "new") {
            let package = if lookup_name == "factor" {
                "base"
            } else {
                "methods"
            };
            // Only a proven base `factor` / methods `new` is a constructor
            // here. `Ordinary` resolves to some other function whose result
            // the constructor stage never modeled, and `Unknown`/
            // `AmbientUncertainty` degrade to an unknown class -- none of
            // them establishes dispatch.
            if !matches!(
                self.special_call_provenance(
                    original_name,
                    original_callee,
                    semantic_name,
                    lookup_name,
                    package,
                    scope,
                ),
                SpecialCallProvenance::Proven
            ) {
                return false;
            }
            if lookup_name == "factor" {
                // The base constructor always attaches class "factor".
                return true;
            }
            return self.methods_new_args_attach_known_class(args);
        }
        false
    }

    /// Whether a proven base `structure(...)` call attaches a *known*
    /// class. Mirrors the argument-shape guards of
    /// [`Self::infer_structure_call`] -- the payload/`.Data` binding, the
    /// `...`/parser-opaque splice forms, and the duplicate-binding
    /// tolerance the constructor stage refuses to pick a side of -- and
    /// then reads the same `class = ...` literal through
    /// [`Self::structure_class_literal`]. `class = NULL` clears the
    /// attribute instead of attaching one, and a literal the stage would
    /// report as `ClassLiteral::Unknown` (a dynamic class) leaves the
    /// class open-world, so neither establishes dispatch.
    fn structure_args_attach_known_class(&self, args: &[Arg], scope: &Scope) -> bool {
        let matched = match_argument_names(
            &[".Data", "..."],
            args.iter().map(|arg| arg.name.as_deref()),
        );
        let Some(payload) = matched.arg_for_param(0) else {
            return false;
        };
        let exact_payloads = args
            .iter()
            .filter(|arg| arg.name.as_deref() == Some(".Data"))
            .count();
        let partial_payloads = args
            .iter()
            .filter(|arg| {
                arg.name
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && ".Data".starts_with(name))
            })
            .count();
        if exact_payloads > 1
            || (exact_payloads == 0 && partial_payloads > 1)
            || args.iter().enumerate().any(|(index, arg)| {
                matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
                    || matches!(&arg.value, Expr::Unknown(_) | Expr::Missing(_))
                    || (index != payload && arg.name.is_none())
            })
        {
            return false;
        }
        // A literal NULL payload degrades the whole construction to
        // `unknown` in the constructor stage; other payloads cannot be
        // proven NULL read-only, and only a provable one matters here.
        if matches!(&args[payload].value, Expr::Null(_)) {
            return false;
        }
        let mut class_args = args
            .iter()
            .filter(|arg| matches!(arg.name.as_deref(), Some("class")));
        let class_arg = match (class_args.next(), class_args.next()) {
            // Absent, or repeated (a runtime-invalid binding the stage
            // refuses to arbitrate): no class is established either way.
            (Some(single), None) => single,
            _ => return false,
        };
        if matches!(&class_arg.value, Expr::Null(_)) {
            return false;
        }
        matches!(
            self.structure_class_literal(&class_arg.value, scope),
            ClassLiteral::Single(_) | ClassLiteral::Multi(_)
        )
    }

    /// Whether a proven `methods::new(...)` call attaches a *known*
    /// class, mirroring the `Class`-binding guards of
    /// [`Self::infer_methods_new`]: an unambiguous `Class` actual (the
    /// stage's duplicate-exact/partial-partial tolerance included), no
    /// `...`/parser-opaque arguments, and a non-empty string literal
    /// outside [`crate::semantic_lists::PLAIN_NEW_CLASSES`] (those lower
    /// to the payload's own plain shape).
    fn methods_new_args_attach_known_class(&self, args: &[Arg]) -> bool {
        let matched = match_argument_names(
            &["Class", "..."],
            args.iter().map(|arg| arg.name.as_deref()),
        );
        let Some(class_index) = matched.arg_for_param(0) else {
            return false;
        };
        let exact = args
            .iter()
            .filter(|arg| arg.name.as_deref() == Some("Class"))
            .count();
        let partial = args
            .iter()
            .filter(|arg| {
                arg.name
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && "Class".starts_with(name))
            })
            .count();
        if exact > 1
            || (exact == 0 && partial > 1)
            || args.iter().any(|arg| {
                matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
                    || matches!(&arg.value, Expr::Unknown(_) | Expr::Missing(_))
            })
        {
            return false;
        }
        matches!(
            &args[class_index].value,
            Expr::String(class, _)
                if !class.is_empty()
                    && !crate::semantic_lists::PLAIN_NEW_CLASSES.contains(&class.as_str())
        )
    }

    /// Non-generic base constructors (`list`, `data.frame`). These do not
    /// perform S3 dispatch in R, so they run before user S3 method lookup.
    pub(crate) fn infer_non_generic_constructor_call(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        arg_types: &[RType],
    ) -> Option<RType> {
        if lookup_name == "list" {
            return Some(self.infer_list(arg_types, args));
        }
        // `data.frame(...)`: a record constructor. Same column-schema
        // logic as `list(...)`, but the result is classed
        // "data.frame" and column lengths are coerced to a common
        // length (R recycles; for v1 we take the max of the known
        // lengths). Only a list/data.frame single argument reuses its
        // column schema directly; a named atomic vector like
        // `c(a = 1, b = 2)` becomes a single-column data frame (#923).
        // Any other class may have its own `as.data.frame` method.
        if lookup_name == "data.frame" {
            if args.len() == 1
                && args[0].name.is_none()
                && arg_types[0].mode == Mode::List
                && (arg_types[0].class.is_classless()
                    || arg_types[0].class == ClassVector::single("data.frame"))
                && let Some(schema) = arg_types[0].columns.clone()
                && !schema
                    .columns
                    .iter()
                    .any(|(col, _)| is_synthesized_list_slot_name(col))
                && (!arg_types[0].class.is_classless()
                    || schema
                        .columns
                        .iter()
                        .all(|(_, col_ty)| is_single_column_list_element(col_ty)))
            {
                let length = if schema.complete {
                    Length::Known(schema.columns.len())
                } else if schema.columns.is_empty() {
                    Length::Unknown
                } else {
                    Length::AtLeast(schema.columns.len())
                };
                let base =
                    RType::new(Mode::List, length).with_class(ClassVector::single("data.frame"));
                let common_len = if arg_types[0].class.is_classless() && !schema.columns.is_empty()
                {
                    let mut len_inputs: Vec<RType> =
                        schema.columns.iter().map(|(_, ty)| ty.clone()).collect();
                    if !schema.complete {
                        len_inputs.push(RType::unknown());
                    }
                    Some(longest_arg_length(&len_inputs))
                } else {
                    None
                };
                return Some(match mangle_schema_names(schema, common_len) {
                    Some(schema) => base.with_columns(schema),
                    None => base,
                });
            }
            return Some(self.infer_data_frame(arg_types, args));
        }
        None
    }

    /// S3-generic base constructors (`c`, `t`, `as.data.frame`). These run
    /// after user S3 dispatch so `c.foo`, `t.foo`, and `as.data.frame.foo`
    /// override base's fast path.
    pub(crate) fn infer_generic_constructor_call(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        arg_types: &[RType],
    ) -> Option<RType> {
        // Built-in: `c(...)` concatenates and produces the common mode.
        if lookup_name == "c" {
            // `recursive` and `use.names` are controls matched after
            // `...`, never elements: R excludes them from the result's
            // mode, length, and names. A `recursive` that may be TRUE
            // can flatten list elements, a length no exact or bounded
            // claim here survives.
            let is_control =
                |arg: &Arg| matches!(arg.name.as_deref(), Some("recursive" | "use.names"));
            if args.iter().any(is_control) {
                let may_flatten = args.iter().any(|arg| {
                    arg.name.as_deref() == Some("recursive")
                        && !matches!(arg.value, Expr::Logical(false, _))
                });
                let (elem_args, elem_types): (Vec<Arg>, Vec<RType>) = args
                    .iter()
                    .zip(arg_types)
                    .filter(|(arg, _)| !is_control(arg))
                    .map(|(arg, ty)| (arg.clone(), ty.clone()))
                    .unzip();
                // Any element not proven atomic may be a list that the
                // flattening empties or turns atomic
                // (`c(list(1, NULL), recursive = TRUE)` is the double 1).
                if may_flatten
                    && elem_types
                        .iter()
                        .any(|ty| !(ty.mode.is_atomic() || ty.mode == Mode::Null))
                {
                    return Some(RType::unknown());
                }
                let result = self.infer_c(&elem_args, &elem_types);
                if let Some(schema) = build_named_schema(&elem_types, &elem_args)
                    .filter(|_| elem_args.iter().any(|argument| argument.name.is_some()))
                {
                    return Some(result.with_columns(Arc::new(schema)));
                }
                return Some(result);
            }
            let result = self.infer_c(args, arg_types);
            if let Some(schema) = build_named_schema(arg_types, args)
                .filter(|_| args.iter().any(|argument| argument.name.is_some()))
            {
                return Some(result.with_columns(Arc::new(schema)));
            }
            return Some(result);
        }

        // `t(x)` is an S3 generic (`t.default`, `t.data.frame`, user `t.*`).
        // `t.data.frame` coerces to an unclassed matrix via `as.matrix()`, so
        // it must not return the data frame or its `$` columns (#923). Only
        // unclassed atomic inputs and plain `data.frame` inputs are modeled
        // here; other classed inputs fall through to S3/S4 dispatch.
        if lookup_name == "t" {
            let input = arg_types.first()?;
            if input.class.is_classless() && input.mode.is_atomic() {
                return Some(RType::new(input.mode, input.length));
            }
            if input.class == ClassVector::single("data.frame") {
                return Some(Self::transpose_data_frame(input));
            }
            return None;
        }

        if lookup_name == "as.data.frame"
            && let Some(input) = arg_types.first()
            && input.mode == Mode::List
            && let Some(schema) = input.columns.clone()
            && !schema.is_empty()
        {
            let length = if schema.complete {
                Length::Known(schema.columns.len())
            } else {
                Length::AtLeast(schema.columns.len())
            };
            return Some(
                RType::new(Mode::List, length)
                    .with_class(ClassVector::single("data.frame"))
                    .with_columns(schema),
            );
        }
        None
    }

    /// Result type of `base::t.data.frame(df)` (`t(as.matrix(df))`): always an
    /// unclassed matrix with no `$` column schema. When every column is a known
    /// classless atomic vector in a complete schema, `as.matrix.data.frame`
    /// coerces up R's atomic ladder (`logical < integer < double < complex <
    /// character`); otherwise the element mode stays unknown while class stays
    /// empty (`oldClass(t(df))` is `NULL` in R).
    fn transpose_data_frame(df: &RType) -> RType {
        let mut mode = Mode::Opaque;
        if let Some(schema) = &df.columns
            && schema.complete
            && !schema.columns.is_empty()
        {
            let mut coerced: Option<Mode> = None;
            let mut all_plain_atomic = true;
            for (_, col) in &schema.columns {
                if !col.class.is_classless() {
                    all_plain_atomic = false;
                    break;
                }
                let rank = match col.mode {
                    Mode::Logical => 0,
                    Mode::Integer => 1,
                    Mode::Double => 2,
                    Mode::Complex => 3,
                    Mode::Character => 4,
                    _ => {
                        all_plain_atomic = false;
                        break;
                    }
                };
                coerced = Some(match coerced {
                    None => col.mode,
                    Some(prev) => {
                        let prev_rank = match prev {
                            Mode::Logical => 0,
                            Mode::Integer => 1,
                            Mode::Double => 2,
                            Mode::Complex => 3,
                            _ => 4,
                        };
                        if rank > prev_rank { col.mode } else { prev }
                    }
                });
            }
            if all_plain_atomic && let Some(joined) = coerced {
                mode = joined;
            }
        }
        RType::new(mode, Length::Unknown).with_class(ClassVector::empty())
    }
}
