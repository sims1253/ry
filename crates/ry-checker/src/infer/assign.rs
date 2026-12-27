//! Assignment targets: plain, replacement-function, class-attribute, and
//! index subassignment.

use super::*;

/// The base replacement function a subassignment of this kind calls.
fn replacement_operator(kind: IndexKind) -> Option<&'static str> {
    match kind {
        IndexKind::Single => Some("[<-"),
        IndexKind::Double => Some("[[<-"),
        IndexKind::Dollar => Some("$<-"),
        IndexKind::Slot => None,
    }
}

impl Checker {
    /// Capture the S4 receiver's value origin before RHS inference runs so an
    /// effectful RHS cannot erase the `RY060` receiver provenance on writes.
    pub(super) fn slot_write_receiver_origin(
        &self,
        target: &Expr,
        scope: &Scope,
    ) -> Option<crate::value_origin::ValueOrigin> {
        match target {
            Expr::Index {
                base,
                kind: IndexKind::Slot,
                ..
            } => self.value_origin_for_expr(base, scope),
            _ => None,
        }
    }

    /// Resolve the S4 receiver's value origin after RHS inference: prefer a
    /// rebound post-RHS origin when the RHS replaced the receiver binding, and
    /// fall back to the pre-RHS origin when the RHS merely invalidated origins
    /// via unknown effects without rebinding it.
    pub(super) fn resolve_slot_write_receiver_origin(
        &self,
        pre: Option<crate::value_origin::ValueOrigin>,
        target: &Expr,
        scope: &Scope,
    ) -> Option<crate::value_origin::ValueOrigin> {
        let post = self.slot_write_receiver_origin(target, scope);
        match (&pre, &post) {
            (_, Some(post_origin)) if pre.as_ref() != Some(post_origin) => post,
            _ => pre,
        }
    }

    /// Run the plain-assignment path: bind `target` (whose value was
    /// already inferred as `vt`) unless the statement is one of the two
    /// special assignment forms the checker models separately — a
    /// class-attribute write (`class(x) <- ...`) or a
    /// replacement-function mutation (`names(x) <- ...`). Returns
    /// whether the plain binding ran; the statement walker layers its
    /// list-origin and function-alias provenance marks on that outcome.
    pub(super) fn try_assign_value(
        &mut self,
        target: &Expr,
        vt: RType,
        class_write: Option<ClassLiteral>,
        slot_receiver_origin: Option<&crate::value_origin::ValueOrigin>,
        scope: &mut Scope,
    ) -> bool {
        if !matches!(target, Expr::Ident { .. }) {
            // Replacement targets evaluate their receiver/subscript and can
            // dispatch through active bindings or user methods. The ordinary
            // assignment model does not prove those effects absent.
            self.invalidate_declaration_identities(scope);
        }
        if binding_name(target).is_none() {
            // Replacement functions may install bindings in the caller.
            scope.invalidate_literal_values();
            scope.invalidate_ops_environment();
        }
        // An environment member assignment (`e$lapply <- ...`, `e[["lapply"]] <- ...`)
        // can rebind a callable in `.GlobalEnv` or an enclosing frame.
        if let Expr::Index {
            base, kind, args, ..
        } = target
            && matches!(
                kind,
                IndexKind::Dollar | IndexKind::Double | IndexKind::Single
            )
        {
            let base_ty = match base.as_ref() {
                Expr::Ident { name, .. } => scope.get(name).cloned().unwrap_or_else(RType::unknown),
                _ => RType::unknown(),
            };
            if base_ty.mode.is_unknown() || matches!(base_ty.mode, Mode::Environment | Mode::Union)
            {
                let bit = match (kind, args.first().map(|a| &a.value)) {
                    (IndexKind::Dollar, Some(Expr::Ident { name, .. })) => {
                        crate::scope::base_apply_rebind_bit(name)
                    }
                    (_, Some(Expr::String(name, _))) => crate::scope::base_apply_rebind_bit(name),
                    (IndexKind::Double | IndexKind::Single, _) => crate::scope::REBIND_OPAQUE,
                    _ => 0,
                };
                scope.uncertainty.prior_base_apply_rebinds |= bit;
            }
        }
        // A replacement call may attach a class to a language value nested
        // in a union member or a record field, where the precise forms below
        // cannot follow it. Its root loses every classless-language proof.
        if let Expr::Call { args, .. } = target
            && let Some(receiver) = args.first().map(|arg| &arg.value)
        {
            let mut root = receiver;
            while let Expr::Index { base, .. } = root {
                root = base;
            }
            if let Expr::Ident { name, .. } = root
                && scope.get(name).is_some_and(|ty| {
                    !(std::ptr::eq(root, receiver) && ty.mode == Mode::Language)
                        && contains_language(ty)
                })
            {
                scope.insert(name.clone(), RType::unknown());
            }
        }

        if self.assign_class_attribute(target, class_write, scope)
            || self.assign_replacement_target(target, &vt, scope)
        {
            return false;
        }
        if !self.discarding
            && let Some(types) = &mut self.assignment_types
            && let Expr::Ident { name, span } = target
            && self.source.get(span.start..span.end) == Some(name.as_str())
        {
            types
                .entry(*span)
                .and_modify(|previous| *previous = previous.clone().join(vt.clone()))
                .or_insert_with(|| vt.clone());
        }
        self.assign_target_with_origin(target, vt, slot_receiver_origin, scope);
        true
    }

    pub(crate) fn assign_target(&mut self, target: &Expr, vt: RType, scope: &mut Scope) {
        self.assign_target_with_origin(target, vt, None, scope);
    }

    fn assign_target_with_origin(
        &mut self,
        target: &Expr,
        vt: RType,
        slot_receiver_origin: Option<&crate::value_origin::ValueOrigin>,
        scope: &mut Scope,
    ) {
        fn has_slot_receiver(expr: &Expr) -> bool {
            matches!(
                expr,
                Expr::Index {
                    kind: IndexKind::Slot,
                    ..
                }
            ) || matches!(expr, Expr::Index { base, .. } if has_slot_receiver(base))
        }
        if has_slot_receiver(target) {
            // Mixed chains such as x@foo$bar and x$foo@bar can replace the
            // root through a custom setter. Do not synthesize record columns
            // or retain a list-origin proof for that root.
            let mut retained_s4_class = None;
            if let Expr::Index {
                base,
                kind,
                args,
                span,
            } = target
            {
                // A direct slot replacement does not invoke the getter. Inner
                // getters in a mixed chain still evaluate through the base.
                let receiver = self.infer(base, scope);
                if *kind == IndexKind::Slot {
                    retained_s4_class = self.check_s4_slot_write(
                        base,
                        &receiver,
                        slot_receiver_origin,
                        args,
                        scope,
                        *span,
                    );
                }
                if matches!(kind, IndexKind::Single | IndexKind::Double) {
                    for argument in args {
                        self.infer(&argument.value, scope);
                    }
                }
            }
            let _ = self.infer_custom_slot_operator(true, scope);
            let mut root = target;
            while let Expr::Index { base, .. } = root {
                root = base;
            }
            if let Expr::Ident { name, .. } = root {
                let updated = match retained_s4_class {
                    Some(class) => RType::unknown().with_class(ClassVector::s4_instance(&class)),
                    None => RType::unknown(),
                };
                scope.insert(name.clone(), updated);
            }
            scope.invalidate_ops_environment();
            return;
        }
        match target {
            Expr::Ident { name, .. } | Expr::String(name, _) => {
                scope.insert(name.clone(), vt);
            }
            Expr::Index {
                base,
                kind,
                args,
                span,
            } => {
                // `x[i] <- v` may dispatch to a `[<-` method that returns
                // any value, so an arithmetic result's non-function fact
                // does not survive it (#972).
                let mut root = base.as_ref();
                while let Expr::Index { base, .. } = root {
                    root = base;
                }
                if let Expr::Ident { name, .. } = root
                    && scope
                        .get(name)
                        .is_some_and(|ty| ty.mode.is_unknown() && ty.value_facts.non_function)
                {
                    scope.insert(name.clone(), RType::unknown());
                }
                // RY126 assignment findings need the receiver type from
                // before the precise handlers rewrite it; they are
                // emitted only when a handler claims the target, since
                // the `infer` fallback below reports through
                // `infer_index` instead. A receiver with no local binding
                // (`iris[1:-2] <- v` on a dataset) gets no findings: a
                // known false negative, as before #967.
                let findings = match base.as_ref() {
                    Expr::Ident { name, .. } => scope
                        .get(name)
                        .map(|receiver| {
                            self.mixed_sign_sequence_findings(receiver, *kind, args, scope)
                        })
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                if self.assign_nested_record_path(target, vt.clone(), scope)
                    || self.assign_index_target(base, *kind, args, vt, *span, scope)
                {
                    for (span, message) in findings {
                        self.emit(Severity::Error, span, "RY126", message);
                    }
                    return;
                }
                // Other indexed assignments `x[i] <- v` etc. are too
                // dynamic for v1; still infer the target so diagnostics on
                // the base expression fire. A name there may be one the
                // assignment creates, so they carry no rename fix.
                let emitted = self.diagnostics.len();
                self.infer(target, scope);
                for diagnostic in &mut self.diagnostics[emitted..] {
                    diagnostic.fix = None;
                }
                // Unmodeled nested writes (`l[[1]][[1]] <- TRUE`,
                // `l$a$b[[1]] <- TRUE`, `names(l)[1] <- "b"`) cannot update
                // nested list schemas in place; invalidate the root plain list
                // after inferring `target` so pre-write diagnostics on the
                // target still fire while downstream reads drop stale fields.
                if !matches!(base.as_ref(), Expr::Ident { .. }) {
                    invalidate_nested_plain_list_root(base, scope);
                } else {
                    clear_string_values_on_target_root(base, scope);
                }
            }
            // `f(x, ...) <- v` calls `f<-`, never the getter `f`, so only
            // the arguments are evaluated here.
            Expr::Call { args, .. } => {
                for argument in args {
                    self.infer(&argument.value, scope);
                }
                // An unaudited replacement (`oldClass<-`, `attributes<-`, a
                // project `f<-`) returns whatever its setter builds, so no
                // mode, length, or class survives it (#862). Audited setters
                // return before reaching here. An already unknown binding
                // keeps its markers, as for `x[i] <- v`. A nested replacement
                // (`mode(l$a) <- "logical"`) invalidates the root plain list's
                // schema so downstream reads do not observe pre-write fields.
                if let Some(first) = args.first().map(|arg| &arg.value) {
                    let mut cursor = first;
                    let mut nested = false;
                    while let Some(next) = match cursor {
                        Expr::Index { base, .. } => Some(base.as_ref()),
                        Expr::Call { args, .. } => args.first().map(|arg| &arg.value),
                        _ => None,
                    } {
                        nested = true;
                        cursor = next;
                    }
                    if let Expr::Ident { name, .. } = cursor {
                        if !nested {
                            if scope.get(name).is_some_and(|ty| *ty != RType::unknown()) {
                                scope.insert(name.clone(), RType::unknown());
                            }
                        } else if let Some(mut root_type) = scope.get(name).cloned() {
                            if root_type.mode == Mode::List {
                                root_type.columns = None;
                                root_type.length = Length::Unknown;
                                scope.insert(name.clone(), root_type);
                            } else if root_type != RType::unknown() {
                                scope.insert(name.clone(), RType::unknown());
                            }
                        }
                    }
                }
            }
            _ => {
                self.infer(target, scope);
            }
        }
    }

    // Resolve the class builder before evaluating its arguments/body. The
    // replacement function itself is looked up after RHS evaluation.
    pub(super) fn prepare_class_attribute(
        &self,
        target: &Expr,
        value: &Expr,
        scope: &Scope,
    ) -> Option<ClassLiteral> {
        let Expr::Call { func, .. } = target else {
            return None;
        };
        matches!(func.as_ref(), Expr::Ident { name, .. } if name == "class").then(|| {
            if matches!(value, Expr::Null(_)) {
                ClassLiteral::Multi(Vec::new())
            } else {
                self.structure_class_literal(value, scope)
            }
        })
    }

    pub(crate) fn assign_class_attribute(
        &mut self,
        target: &Expr,
        class_write: Option<ClassLiteral>,
        scope: &mut Scope,
    ) -> bool {
        let Expr::Call { func, args, .. } = target else {
            return false;
        };
        if !matches!(func.as_ref(), Expr::Ident { name, .. } if name == "class") {
            return false;
        }
        let Some(Expr::Ident { name, .. }) = args.first().map(|arg| &arg.value) else {
            return false;
        };
        let Some(base) = scope.get(name).cloned() else {
            return false;
        };
        if args.len() != 1
            || args[0].name.as_deref().is_some_and(|name| name != "x")
            || scope.data_mask_unknown
            || ry_typeshed::has_user_stub(&self.user_stubs, "base")
            || !self.resolves_to_base("class<-", scope)
            || self.literal_bindings_may_be_shadowed(
                ["class<-", "`class<-`"],
                &HashSet::new(),
                scope,
            )
        {
            scope.insert(name.clone(), RType::unknown());
            return true;
        }
        let class_write = class_write.unwrap_or(ClassLiteral::Unknown);
        let singleton = match &class_write {
            ClassLiteral::Single(class) => Some(class.as_str()),
            ClassLiteral::Multi(classes) if classes.len() == 1 => Some(classes[0].as_str()),
            _ => None,
        };
        // A dynamic class may select a storage-coercing intrinsic class. R
        // applies those coercions only to singleton class vectors.
        if matches!(class_write, ClassLiteral::Unknown)
            || singleton.is_some_and(|class| {
                crate::semantic_lists::CLASS_ASSIGNMENT_COERCERS.contains(&class)
            })
        {
            scope.insert(name.clone(), RType::unknown());
            return true;
        }
        let class = match class_write {
            ClassLiteral::Single(class) => ClassVector::single(&class),
            ClassLiteral::Multi(classes) => {
                let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
                ClassVector::from_slice(&classes)
            }
            ClassLiteral::Unknown => ClassVector::unknown(),
        };
        scope.insert(name.clone(), base.with_class(class));
        true
    }

    /// Replacement calls such as `dimnames(x) <- value` mutate `x`; the
    /// accessor expression is not an ordinary read/call that should be
    /// argument-checked. Keep the binding but conservatively forget its shape.
    pub(crate) fn assign_replacement_target(
        &mut self,
        target: &Expr,
        value: &RType,
        scope: &mut Scope,
    ) -> bool {
        let Expr::Call { func, args, .. } = target else {
            return false;
        };
        let Expr::Ident { name: accessor, .. } = func.as_ref() else {
            return false;
        };
        if accessor == "length"
            && let [
                Arg {
                    name: None,
                    value: Expr::Ident { name, .. },
                    ..
                },
            ] = args.as_slice()
            && let Some(resized) = scope
                .get(name)
                .and_then(|base| self.base_length_replacement(base, value, scope))
        {
            scope.insert(name.clone(), resized);
            return true;
        }
        if let Some((name, kept)) = self.audited_base_setter(accessor, args, scope) {
            let had_list_origin = scope.has_list_origin(&name);
            scope.insert(name.clone(), kept);
            if had_list_origin {
                scope.mark_list_origin(name);
            }
            return true;
        }
        if !matches!(
            accessor.as_str(),
            "names"
                | "dimnames"
                | "colnames"
                | "rownames"
                | "attr"
                | "levels"
                | "environment"
                | "storage.mode"
                | "mode"
        ) {
            return false;
        }
        let Some(Expr::Ident { name, .. }) = args.first().map(|arg| &arg.value) else {
            return false;
        };
        // Base coercion or a custom setter can replace list storage with an
        // atomic vector. Unknown setter results cannot retain this proof.
        let had_list_origin =
            !matches!(accessor.as_str(), "storage.mode" | "mode") && scope.has_list_origin(name);
        scope.insert(name.clone(), RType::unknown());
        if had_list_origin {
            scope.mark_list_origin(name.clone());
        }
        true
    }

    /// The type a base setter whose effect GNU R 4.6.1 proves leaves on its
    /// target, or `None` when the write may dispatch, the setter may be
    /// masked, or the effect is not provable (the target then widens):
    ///
    /// - `comment<-` and `attr<-` with an ordinary attribute name are not
    ///   generic and keep the whole value, data frames and lists included.
    /// - `environment<-` keeps a value that is not a function. A function
    ///   keeps its mode, but what it returns may change.
    /// - `levels<-`, `names<-`, `dim<-` and `dimnames<-` are internal
    ///   generics, which dispatch only on a class attribute
    ///   (`levels<-.factor`, `dimnames<-.data.frame`). A provably classless
    ///   value keeps its mode, length and class. `names<-`, `dim<-` and
    ///   `dimnames<-` replace or drop the names a list schema records.
    /// - `is.na<-` dispatches with `UseMethod`, implicit classes included.
    ///   With no project method, a classless vector or list keeps its mode
    ///   and may grow (`is.na(x) <- 5` pads to length 5).
    ///
    /// `storage.mode<-` and `mode<-` change the mode, and `units<-` works
    /// only through `units<-.difftime`, so they stay unaudited.
    fn audited_base_setter(
        &self,
        accessor: &str,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<(String, RType)> {
        let (target, rest) = args.split_first()?;
        let Expr::Ident { name, .. } = &target.value else {
            return None;
        };
        if target.name.as_deref().is_some_and(|name| name != "x") {
            return None;
        }
        let base = scope.get(name)?;
        if *base == RType::unknown()
            || !self.base_setter_is_unmasked(&format!("{accessor}<-"), scope)
        {
            return None;
        }
        fn classless(ty: &RType) -> bool {
            !ty.class.storage_proxy
                && ty.class.is_classless()
                && ty
                    .members
                    .iter()
                    .flat_map(|members| members.iter())
                    .all(classless)
        }
        let kept = match (accessor, rest) {
            ("comment", []) => base.clone(),
            ("attr", [which])
                if which.name.as_deref().is_none_or(|name| name == "which")
                    // Attributes that change what ry tracks or what R
                    // dispatches on take the unaudited path.
                    && matches!(&which.value, Expr::String(attribute, _)
                        if !matches!(
                            attribute.as_str(),
                            "names" | "dim" | "dimnames" | "class" | "tsp" | "row.names" | "levels"
                        )) =>
            {
                base.clone()
            }
            ("environment", []) if !base.mode.is_unknown() && base.mode != Mode::Function => {
                base.clone()
            }
            ("levels", []) if classless(base) => base.clone(),
            // A union's members would keep their old schemas.
            ("names" | "dim" | "dimnames", []) if classless(base) && base.members.is_none() => {
                RType {
                    columns: None,
                    ..base.clone()
                }
            }
            ("is.na", [])
                if classless(base)
                    && matches!(
                        base.mode,
                        Mode::Logical
                            | Mode::Integer
                            | Mode::Double
                            | Mode::Complex
                            | Mode::Character
                            | Mode::List
                    )
                    && !self.implicit_class_method_may_apply("is.na<-", base, scope) =>
            {
                RType::new(base.mode, Length::lower_bound(base.length.min_possible()))
            }
            _ => return None,
        };
        // A written attribute is one `@` may read, so the value is no
        // longer a proven S4 instance with only its class's slots.
        let mut kept = kept;
        kept.class.s4_instance = None;
        Some((name.clone(), kept))
    }

    /// Whether `UseMethod(generic)` may find a method other than base's
    /// default for a classless value: a project method for its implicit
    /// class (`is.na<-.character`, `is.na<-.numeric`, `is.na<-.matrix`) or
    /// a project `is.na<-.default`.
    fn implicit_class_method_may_apply(&self, generic: &str, base: &RType, scope: &Scope) -> bool {
        let implicit: &[&str] = match base.mode {
            Mode::Logical => &["logical"],
            Mode::Integer => &["integer", "numeric"],
            Mode::Double => &["double", "numeric"],
            Mode::Complex => &["complex"],
            Mode::Character => &["character"],
            Mode::List => &["list"],
            _ => return true,
        };
        // A value with `dim` also dispatches on "matrix" and "array"; ry does
        // not track `dim`, so those count for every value.
        let groups: [&[&str]; 3] = [implicit, &["matrix", "array"], &["default"]];
        groups.into_iter().any(|classes| {
            let receiver =
                RType::new(base.mode, base.length).with_class(ClassVector::from_slice(classes));
            self.s3_method_may_apply(generic, &receiver, scope)
        }) || self.project_defines_method(|name| name == generic)
    }

    /// Whether `setter` is base R's: no data mask, project base stub, or
    /// binding of the name may replace it.
    fn base_setter_is_unmasked(&self, setter: &str, scope: &Scope) -> bool {
        !scope.data_mask_unknown
            && !ry_typeshed::has_user_stub(&self.user_stubs, "base")
            && self.resolves_to_base(setter, scope)
            && !self.literal_bindings_may_be_shadowed(
                [setter, format!("`{setter}`").as_str()],
                &HashSet::new(),
                scope,
            )
    }

    /// Base `length<-` on a classless atomic vector or list keeps its
    /// storage mode and truncates or pads (with `NA` or `NULL`) to the new
    /// length, dropping `dim`. A classed value may dispatch to a method.
    fn base_length_replacement(&self, base: &RType, value: &RType, scope: &Scope) -> Option<RType> {
        // A storage proxy (`Sys.Date() + 1`) hides a class R keeps.
        if base.class.storage_proxy
            || !base.class.is_classless()
            || !matches!(
                base.mode,
                Mode::Logical
                    | Mode::Integer
                    | Mode::Double
                    | Mode::Complex
                    | Mode::Character
                    | Mode::Raw
                    | Mode::List
            )
            || !self.base_setter_is_unmasked("length<-", scope)
        {
            return None;
        }
        // R truncates a fractional length; NA or a negative one is an error.
        let length = match value.value_facts.numeric_bounds {
            Some((low, high))
                if low == high
                    && value.length == Length::One
                    && matches!(value.mode, Mode::Integer | Mode::Double) =>
            {
                let length = f64::from_bits(low);
                if !(length.is_finite() && length >= 0.0) {
                    return None;
                }
                crate::exact_length(length as usize)
            }
            _ => Length::Unknown,
        };
        Some(RType::new(base.mode, length))
    }

    pub(crate) fn assign_nested_record_path(
        &mut self,
        target: &Expr,
        value: RType,
        scope: &mut Scope,
    ) -> bool {
        struct PathStep<'a> {
            name: Option<String>,
            kind: IndexKind,
            args: &'a [Arg],
        }
        // Each step is the field it names, or `None` for one that ry does
        // not model (`[[i]]`, `[[1]]`, `[i]`).
        fn path<'a>(expr: &'a Expr, steps: &mut Vec<PathStep<'a>>) -> Option<String> {
            match expr {
                Expr::Ident { name, .. } => Some(name.clone()),
                Expr::Index {
                    base, kind, args, ..
                } if !matches!(kind, IndexKind::Slot) => {
                    let root = path(base, steps)?;
                    steps.push(PathStep {
                        name: assigned_column_name(*kind, args).map(str::to_string),
                        kind: *kind,
                        args,
                    });
                    Some(root)
                }
                _ => None,
            }
        }
        fn write(base: RType, steps: &[PathStep<'_>], value: RType) -> RType {
            let Some((step, rest)) = steps.split_first() else {
                return value;
            };
            let Some(field) = step.name.as_deref() else {
                // An unmodelled step may replace any element of `base`, so
                // `base` forgets its element types rather than letting the
                // write land on a field the path never named (#708).
                if !matches!(base.mode, Mode::List | Mode::Null) {
                    return RType::unknown();
                }
                let mut schema = match &base.columns {
                    Some(schema) if base.class.contains("data.frame") => (**schema).clone(),
                    _ => ColumnSchema::default(),
                };
                schema.complete = false;
                let mut base = base.with_columns(Arc::new(schema));
                base.mode = Mode::List;
                base.length = Length::Unknown;
                return base;
            };
            if crate::infer::construct::is_synthesized_list_slot_name(field) {
                // Explicit `[[N]]` names collide with synthetic positional keys;
                // clear the schema instead of deleting or overwriting a slot by name.
                let mut updated = base;
                updated.columns = None;
                updated.length = Length::Unknown;
                return updated;
            }
            if rest.is_empty() {
                let presence = crate::name_presence(&base, field);
                let definitely_null = matches!(value.mode, Mode::Null);
                let may_be_null = crate::may_delete_element(&value);
                let mut updated = base;
                if definitely_null {
                    remove_column_with_length(&mut updated, field, presence);
                    return updated;
                }
                updated = type_with_assigned_column(updated, field, value);
                if may_be_null {
                    if let Some(schema) = updated.columns.as_ref() {
                        let mut schema = (**schema).clone();
                        schema.complete = false;
                        updated = updated.with_columns(Arc::new(schema));
                    }
                    updated.length = Length::Unknown;
                } else {
                    extend_length_for_new_name(&mut updated, presence);
                }
                return updated;
            }
            let presence = crate::name_presence(&base, field);
            let definitely_null = matches!(value.mode, Mode::Null);
            let may_skip_parent = crate::may_delete_element(&value);
            let partial_match = matches!(presence, crate::NamePresence::Absent)
                && base
                    .columns
                    .as_ref()
                    .is_some_and(|schema| schema.unique_prefix_match(field).is_some());
            let existing_field = base.columns.as_ref().and_then(|schema| schema.get(field));
            // A classed or storage-proxy child setter (`$<-.drop`, `[[<-.foo`)
            // may return NULL, causing the outer base `$<-` to delete `field`.
            let child_may_dispatch = existing_field
                .as_ref()
                .is_some_and(|ty| !ty.class.is_classless() || ty.class.storage_proxy);
            if child_may_dispatch {
                let mut updated = base;
                updated.columns = None;
                updated.length = Length::Unknown;
                return updated;
            }
            // In R, `l$a$b <- NULL` leaves an absent non-prefix field untouched,
            // deletes `a` if `l$a` is `NULL`, and reads a unique prefix match
            // via `$` before writing to `field`.
            if definitely_null && matches!(presence, crate::NamePresence::Absent) && !partial_match
            {
                return base;
            }
            if definitely_null
                && !partial_match
                && existing_field
                    .as_ref()
                    .is_some_and(|ty| ty.mode == Mode::Null)
            {
                let mut updated = base;
                remove_column_with_length(&mut updated, field, presence);
                return updated;
            }
            if partial_match
                || (may_skip_parent
                    && (!matches!(presence, crate::NamePresence::Present)
                        || existing_field
                            .as_ref()
                            .is_some_and(|ty| ty.mode == Mode::Null || ty.mode.is_unknown())))
            {
                let mut updated = base;
                updated.columns = None;
                updated.length = Length::Unknown;
                return updated;
            }
            let child = existing_field
                .filter(|ty| ty.mode == Mode::List || ty.mode.is_unknown_or_non_vector())
                .unwrap_or_else(|| {
                    RType::new(Mode::List, Length::Unknown).with_columns(Arc::new(ColumnSchema {
                        columns: Vec::new(),
                        complete: false,
                        locally_constructed: false,
                    }))
                });
            let child = write(child, rest, value);
            let mut updated = type_with_assigned_column(base, field, child);
            if may_skip_parent {
                updated.length = Length::lower_bound(updated.length.min_possible());
            } else {
                extend_length_for_new_name(&mut updated, presence);
            }
            updated
        }

        let mut steps = Vec::new();
        let Some(root) = path(target, &mut steps) else {
            return false;
        };
        // `x[...] <- v` and `x$f[...] <- v` belong to `assign_index_target`.
        // A path starting with an unmodelled step (`x[[i]]$f <- v`) keeps the
        // read-side fallback, which checks the inner getters.
        let claimed = steps.len() >= 2
            && steps[0].name.is_some()
            && (steps.len() >= 3 || steps[1].name.is_some());
        if !claimed {
            return false;
        }
        let Some(root_type) = scope.get(&root).cloned() else {
            return false;
        };
        // Plain lists, data frames, `NULL`, unknown values, and list-or-`NULL`
        // unions have base nested record semantics; atomic vectors and classed
        // non-`data.frame` roots must not fabricate list schemas. For rejected
        // roots, infer only the inner read chain (`target.base`) plus any final
        // computed subscript arguments (never the final `$` or `[[` as a read,
        // because R calls `$<-`/`[[<-` there), then invalidate the root.
        if !is_supported_nested_record_root(&root_type) {
            if let Expr::Index {
                base, kind, args, ..
            } = target
            {
                let mut base_index_spans = Vec::new();
                let mut cursor = base.as_ref();
                while let Expr::Index {
                    base: inner, span, ..
                } = cursor
                {
                    base_index_spans.push(*span);
                    cursor = inner.as_ref();
                }
                let emitted = self.diagnostics.len();
                self.infer(base, scope);
                // Intermediate steps on the target's base spine (`s$df$fresh[1:3] <- 1`,
                // `s$df[["fresh"]][...] <- 1`) may create a new column via nested
                // replacement (`$<-`/`[[<-`), so suppress `RY060` emitted directly on
                // those spine nodes while preserving `RY061`, `RY010`, and any `RY060`
                // inside computed subscript arguments.
                let mut idx = emitted;
                while idx < self.diagnostics.len() {
                    if self.diagnostics[idx].code == "RY060"
                        && base_index_spans.contains(&self.diagnostics[idx].span)
                    {
                        self.diagnostics.remove(idx);
                    } else {
                        idx += 1;
                    }
                }
                if !matches!(kind, IndexKind::Dollar | IndexKind::Slot) {
                    self.infer_subscript_args(args, false, scope);
                }
                for diagnostic in &mut self.diagnostics[emitted..] {
                    if diagnostic.code == "RY060" {
                        diagnostic.fix = None;
                    }
                }
                invalidate_nested_plain_list_root(base, scope);
            }
            return true;
        }
        let operators_base = steps
            .iter()
            .filter_map(|step| replacement_operator(step.kind))
            .all(|operator| {
                self.resolves_to_base(operator, scope)
                    && !ops_chooser::operator_rebound(self, operator, scope)
            });
        // Infer all computed subscript arguments along the path so diagnostics
        // and side effects inside intermediate `[` / `[[` steps are not dropped.
        let mut current_receiver = Some(root_type.clone());
        for step in &steps {
            if !matches!(step.kind, IndexKind::Dollar | IndexKind::Slot) {
                let always_forced =
                    operators_base && current_receiver.as_ref().is_some_and(receiver_is_classless);
                self.infer_subscript_args(step.args, always_forced, scope);
            }
            current_receiver = match step.name.as_deref() {
                Some(field) => current_receiver
                    .as_ref()
                    .and_then(|ty| ty.columns.as_ref())
                    .and_then(|schema| schema.get(field)),
                None => None,
            };
        }
        if !root_type.class.contains("data.frame") && !operators_base {
            scope.insert(root, RType::unknown());
            return true;
        }
        scope.insert(root, write(root_type, &steps, value));
        true
    }

    /// The result type of a classless replacement write. When a user
    /// replacement is what actually runs, it may return anything, so the
    /// answer is unknown rather than base R's coercion.
    fn classless_subassignment(
        &self,
        base: &RType,
        kind: IndexKind,
        args: &[Arg],
        value: &RType,
        scope: &Scope,
    ) -> RType {
        let Some(operator) = replacement_operator(kind) else {
            return RType::unknown();
        };
        if self.resolves_to_base(operator, scope)
            && !ops_chooser::operator_rebound(self, operator, scope)
        {
            crate::type_after_classless_subassignment(base, kind, args, value)
        } else {
            RType::unknown()
        }
    }

    pub(crate) fn assign_index_target(
        &mut self,
        base: &Expr,
        kind: IndexKind,
        args: &[Arg],
        vt: RType,
        span: Span,
        scope: &mut Scope,
    ) -> bool {
        if let Expr::Index {
            base: root,
            kind: field_kind,
            args: field_args,
            ..
        } = base
        {
            if let Expr::Ident {
                name: root_name, ..
            } = root.as_ref()
                && let Some(field) = assigned_column_name(*field_kind, field_args)
            {
                let Some(root_type) = scope.get(root_name).cloned() else {
                    return false;
                };
                if !is_supported_nested_record_root(&root_type) {
                    return false;
                }
                if root_type.class.contains("data.frame") {
                    if let Some(schema) = &root_type.columns {
                        if schema.complete
                            && schema.get(field).is_none()
                            && schema.names().iter().any(|name| name.starts_with(field))
                        {
                            self.emit_undefined_column(
                                field,
                                schema,
                                span,
                                None,
                                scope.value_origin(root_name),
                            );
                        }
                    }
                }
                let operators_base = [
                    replacement_operator(*field_kind),
                    replacement_operator(kind),
                ]
                .into_iter()
                .flatten()
                .all(|operator| {
                    self.resolves_to_base(operator, scope)
                        && !ops_chooser::operator_rebound(self, operator, scope)
                });
                let root_classless = receiver_is_classless(&root_type);
                if !matches!(*field_kind, IndexKind::Dollar | IndexKind::Slot) {
                    self.infer_subscript_args(field_args, root_classless && operators_base, scope);
                }
                let child_classless = root_type
                    .columns
                    .as_ref()
                    .and_then(|schema| schema.get(field))
                    .is_some_and(|ty| receiver_is_classless(&ty));
                if !matches!(kind, IndexKind::Dollar | IndexKind::Slot) {
                    self.infer_subscript_args(
                        args,
                        root_classless && child_classless && operators_base,
                        scope,
                    );
                }
                if !root_type.class.contains("data.frame") && !operators_base {
                    scope.insert(root_name.clone(), RType::unknown());
                    return true;
                }
                let mut field_type = root_type
                    .columns
                    .as_ref()
                    .and_then(|schema| schema.get(field))
                    .unwrap_or_else(|| {
                        if root_type.class.contains("data.frame") {
                            vt.clone()
                        } else {
                            // `l$a[[1L]] <- TRUE` on an absent field creates `list(TRUE)`,
                            // not a scalar logical; keep newly created child modes unknown.
                            RType::unknown()
                        }
                    });
                let child_may_dispatch =
                    !field_type.class.is_classless() || field_type.class.storage_proxy;
                // Nested subassignment (`l$a[[1]] <- TRUE`, `l$a$k <- ...`)
                // mutates the child without updating its inner schema, length,
                // or coerced mode.
                clear_string_values_deep(&mut field_type);
                if field_type.mode == Mode::List {
                    field_type.columns = None;
                    field_type.length = Length::Unknown;
                    field_type.value_facts = ry_core::types::ValueFacts::default();
                } else if !root_type.class.contains("data.frame") {
                    if field_type.mode != vt.mode {
                        field_type = RType::unknown();
                    } else {
                        field_type.length = Length::Unknown;
                        field_type.value_facts = ry_core::types::ValueFacts::default();
                    }
                } else {
                    field_type.value_facts = ry_core::types::ValueFacts::default();
                }
                let presence = crate::name_presence(&root_type, field);
                let is_plain_list =
                    root_type.mode == Mode::List && !root_type.class.contains("data.frame");
                let mut updated = type_with_assigned_column(root_type, field, field_type);
                if crate::infer::construct::is_synthesized_list_slot_name(field)
                    || (is_plain_list && child_may_dispatch)
                {
                    updated.columns = None;
                    updated.length = Length::Unknown;
                } else if crate::may_delete_element(&vt) {
                    updated.length = Length::lower_bound(updated.length.min_possible());
                } else {
                    extend_length_for_new_name(&mut updated, presence);
                }
                scope.insert(root_name.clone(), updated);
                return true;
            }
            // Deeper or positional nested writes (`l[[1]][[1]] <- TRUE`,
            // `l$a$b[[1]] <- TRUE`) fall back to `assign_target`, which infers
            // the target first and then invalidates the root plain list.
            return false;
        }
        let Expr::Ident {
            name: base_name, ..
        } = base
        else {
            return false;
        };
        let base_t = match scope.get(base_name) {
            Some(base_t) => base_t.clone(),
            None => {
                // `iris$b <- v` on a name bound only outside, such as a
                // dataset, writes a modified local copy of that value. A
                // replacement operator rebound in the project may return
                // anything. Attached packages export `$<-` methods, not a
                // plain `$<-`, so the search path is not consulted.
                let base_t = self.infer(base, scope);
                let Some(operator) = replacement_operator(kind) else {
                    return true;
                };
                let rebound = !self.resolves_to_base_lenient(operator, scope)
                    || ops_chooser::operator_rebound(self, operator, scope);
                let modelled = base_t.columns.is_some()
                    || (base_t.mode.is_atomic() && base_t.class.is_classless());
                if !modelled || rebound {
                    if !rebound && !matches!(kind, IndexKind::Dollar | IndexKind::Slot) {
                        for arg in args {
                            self.infer(&arg.value, scope);
                        }
                    }
                    if modelled {
                        // A rebound `$<-`/`[[<-`/`[<-` still binds a local copy
                        // of the dataset; record it as unknown so later reads
                        // do not fall back to the unmodified global type.
                        scope.insert(base_name.clone(), RType::unknown());
                    }
                    return true;
                }
                base_t
            }
        };
        if matches!(kind, IndexKind::Dollar) && index::dollar_atomic_receiver_may_dispatch(&base_t)
        {
            // `$<-` may replace the whole value and write to its caller.
            scope.invalidate_unknown_effects();
            return true;
        }
        if matches!(base_t.mode, Mode::List)
            && !base_t.class.contains("data.frame")
            && let Some(operator) = replacement_operator(kind)
            && (!self.resolves_to_base(operator, scope)
                || ops_chooser::operator_rebound(self, operator, scope))
        {
            if !matches!(kind, IndexKind::Dollar | IndexKind::Slot) {
                self.infer_subscript_args(args, false, scope);
            }
            scope.insert(base_name.clone(), RType::unknown());
            return true;
        }
        if matches!(kind, IndexKind::Single)
            && !(base_t.mode.is_atomic() && base_t.class.is_classless()
                || matches!(base_t.mode, Mode::Null))
        {
            let plain_list = base_t.mode == Mode::List && !base_t.class.contains("data.frame");
            let names = args
                .first()
                .and_then(|arg| {
                    if plain_list {
                        self.exact_string_literals(&arg.value, scope)
                    } else {
                        let lits = string_literals(&arg.value);
                        (!lits.is_empty()).then_some(lits)
                    }
                })
                .unwrap_or_default();
            if !names.is_empty() {
                let mut updated = base_t;
                let is_frame = updated.class.contains("data.frame");
                if names
                    .iter()
                    .any(|name| crate::infer::construct::is_synthesized_list_slot_name(name))
                {
                    updated.columns = None;
                    updated.length = Length::Unknown;
                    scope.insert(base_name.clone(), updated);
                    return true;
                }
                // R resolves a repeated unmatched subscript to its first
                // occurrence for plain lists and vectors, but not for data
                // frames or the empty name; those add one entry per
                // occurrence.
                // R dedups a repeated non-empty name to its first occurrence
                // for plain lists and vectors, but not for data frames; the
                // empty name is never matched, so it adds every time.
                let base_snapshot = is_frame.then(|| updated.clone());
                let mut added = 0;
                let mut certain = true;
                for name in names {
                    if name.is_empty() {
                        if is_frame {
                            // `df[""] <- v` errors; no length is provable.
                            certain = false;
                        } else {
                            added += 1;
                        }
                    } else {
                        let source = base_snapshot.as_ref().unwrap_or(&updated);
                        match crate::name_presence(source, &name) {
                            crate::NamePresence::Absent => added += 1,
                            crate::NamePresence::Unknown => certain = false,
                            crate::NamePresence::Present => {}
                        }
                    }
                    let assigned = if !is_frame && updated.mode == Mode::List {
                        if vt.mode.is_atomic()
                            && vt.class.is_classless()
                            && !vt.length.may_be_empty()
                        {
                            vt.element()
                        } else {
                            RType::unknown()
                        }
                    } else {
                        vt.clone()
                    };
                    updated = type_with_assigned_column(updated, &name, assigned);
                }
                if !is_frame && updated.mode == Mode::List && crate::may_delete_element(&vt) {
                    if let Some(schema) = updated.columns.as_ref() {
                        let mut schema = (**schema).clone();
                        schema.complete = false;
                        updated = updated.with_columns(Arc::new(schema));
                    }
                    updated.length = Length::Unknown;
                } else if added > 0 || !certain {
                    let floor = updated.length.min_possible().saturating_add(added);
                    updated.length = if certain {
                        match updated.length.exact() {
                            Some(length) => crate::exact_length(length.saturating_add(added)),
                            None => Length::lower_bound(floor),
                        }
                    } else {
                        // An incomplete schema may already hold one of
                        // these names, so only the minimum is provable.
                        Length::lower_bound(floor)
                    };
                }
                scope.insert(base_name.clone(), updated);
                return true;
            }
        }
        if matches!(kind, IndexKind::Single | IndexKind::Double)
            && matches!(base_t.mode, Mode::Integer | Mode::Double)
            && base_t.columns.is_none()
        {
            for argument in args {
                self.infer(&argument.value, scope);
            }
            let only_missing = matches!(kind, IndexKind::Single)
                && args.len() == 1
                && !base_t.class.is_unknown()
                && !base_t.class.has_known_class()
                && self.resolves_to_base("[<-", scope)
                && !ops_chooser::operator_rebound(self, "[<-", scope)
                && matches!(&args[0].value,
                    Expr::Call { func, args: check_args, .. }
                        if check_args.len() == 1
                            && check_args[0].name.as_deref().is_none_or(|name| name == "x")
                            && matches!(&check_args[0].value, Expr::Ident { name, .. } if name == base_name)
                            && call::callee_name(func).as_deref() == Some("is.na")
                            && matches!(self.special_call_provenance(
                                "is.na", func, "is.na", "is.na", "base", scope,
                            ), crate::resolve::SpecialCallProvenance::Proven)
                );
            // A plain write takes the subassignment model; only an
            // `is.na(x)` repair needs the shape-preserving logic below.
            if !only_missing && base_t.class.is_classless() {
                let updated = self.classless_subassignment(&base_t, kind, args, &vt, scope);
                scope.insert(base_name.clone(), updated);
                return true;
            }
            let mut updated = base_t;
            let numeric_replacement = matches!(vt.mode, Mode::Integer | Mode::Double)
                && !vt.class.is_unknown()
                && !vt.class.has_known_class();
            let no_selection = only_missing
                && numeric_replacement
                && (matches!(updated.length, Length::Zero | Length::Known(0))
                    || (updated.value_facts.all_values_known
                        && !updated.value_facts.prior_na
                        && updated.value_facts.new_na == ry_core::types::NewNaProvenance::None));
            if only_missing {
                // An `is.na(x)` repair keeps the shape but still coerces
                // the mode (`x[is.na(x)] <- "none"` makes a character
                // vector).
                updated.mode = updated.mode.combine_result(vt.mode);
            }
            if only_missing
                && numeric_replacement
                && vt.value_facts.all_values_known
                && !vt.value_facts.prior_na
                && vt.value_facts.new_na == ry_core::types::NewNaProvenance::None
                && !vt.length.may_be_empty()
            {
                if !no_selection {
                    // A scalar is recycled to every selected NA. A vector's
                    // extrema need not occur among the values actually used.
                    // Mixed cast results may also lack the surviving bounds.
                    if updated.value_facts.all_values_known
                        && (updated.value_facts.prior_na
                            || matches!(
                                updated.value_facts.new_na,
                                ry_core::types::NewNaProvenance::ProvenContains
                                    | ry_core::types::NewNaProvenance::ProvenOnly
                            ))
                        && matches!(vt.length, Length::One | Length::Known(1))
                        && (updated.value_facts.numeric_bounds.is_some()
                            || updated.value_facts.new_na
                                != ry_core::types::NewNaProvenance::ProvenContains)
                    {
                        updated.value_facts.prior_na = false;
                        updated.value_facts.new_na = ry_core::types::NewNaProvenance::None;
                        updated.value_facts = updated.value_facts.merge_vector(vt.value_facts);
                    } else {
                        updated.value_facts = ry_core::types::ValueFacts::default();
                    }
                }
                if self
                    .held_cast
                    .as_ref()
                    .is_some_and(|held| held.warned && held.repair == span)
                {
                    // The block's previous statement introduced these NAs.
                    self.held_cast = None;
                }
            } else if !no_selection {
                updated.value_facts = ry_core::types::ValueFacts::default();
            }
            if !no_selection {
                updated.string_values = None;
            }
            scope.insert(base_name.clone(), updated);
            return true;
        }
        // A classless atomic (or `NULL`) receiver takes R's subassignment
        // coercion: the mode joins upward, a named write extends the
        // names, and the length follows the touched subscript (#839).
        // `$<-` on an atomic vector converts it to a list with a warning;
        // the `$` error RY061 reports is the read side, so no replacement
        // raises it (#840).
        if (base_t.mode.is_atomic() || matches!(base_t.mode, Mode::Null))
            && base_t.class.is_classless()
            && matches!(
                kind,
                IndexKind::Dollar | IndexKind::Single | IndexKind::Double
            )
        {
            // `$` names its field, it does not evaluate an expression, so
            // only the computed subscript kinds have arguments to infer.
            if !matches!(kind, IndexKind::Dollar) {
                for argument in args {
                    self.infer(&argument.value, scope);
                }
            }
            let updated = self.classless_subassignment(&base_t, kind, args, &vt, scope);
            scope.insert(base_name.clone(), updated);
            return true;
        }
        if matches!(kind, IndexKind::Double)
            && matches!(base_t.mode, Mode::List)
            && base_t.class.is_classless()
            && self.resolves_to_base("[[<-", scope)
            && !ops_chooser::operator_rebound(self, "[[<-", scope)
        {
            // On a class-less list base `x[[N]] <- v` replaces a recorded
            // `[[N]]` element like `$<-` does. `list()` numbers only unnamed
            // elements, so the key is the position only when no element is
            // named. A value that may be NULL could drop the element and
            // shift the rest. Both take the computed-index path below.
            let key = args
                .first()
                .and_then(|arg| extract_literal_int(&arg.value))
                .map(|index| format!("[[{index}]]"));
            if let Some(key) = key.filter(|key| {
                !vt.mode.is_unknown()
                    && !matches!(vt.mode, Mode::Null | Mode::Union)
                    && base_t
                        .columns
                        .as_ref()
                        .is_some_and(|schema| schema.get(key).is_some() && schema.is_positional())
            }) {
                scope.insert(
                    base_name.clone(),
                    type_with_assigned_column(base_t, &key, vt),
                );
                return true;
            }
        }
        let Some(col) = assigned_column_name(kind, args) else {
            // A dynamic `$`/`[[` write proves that the record may contain
            // additional fields. Preserve known fields but mark the schema
            // incomplete so a later unknown-field read degrades to opaque
            // instead of emitting RY060. A positional `[[` or `[` write on a
            // class-less list may replace or drop any element, so it forgets
            // the element types. A classed list may have its own method.
            if matches!(
                kind,
                IndexKind::Dollar | IndexKind::Double | IndexKind::Single
            ) && matches!(base_t.mode, Mode::List | Mode::Null)
            {
                let base_operator = replacement_operator(kind).is_some_and(|operator| {
                    self.resolves_to_base(operator, scope)
                        && !ops_chooser::operator_rebound(self, operator, scope)
                });
                if !matches!(kind, IndexKind::Dollar) {
                    self.infer_subscript_args(
                        args,
                        base_t.class.is_classless() && base_operator,
                        scope,
                    );
                }
                let mut schema = base_t
                    .columns
                    .as_ref()
                    .map(|schema| (**schema).clone())
                    .unwrap_or_default();
                if matches!(kind, IndexKind::Double | IndexKind::Single)
                    && base_t.class.is_classless()
                {
                    schema.columns.clear();
                } else {
                    for (_, col_ty) in &mut schema.columns {
                        clear_string_values_deep(col_ty);
                    }
                }
                schema.complete = false;
                let old = base_t.length;
                let mut updated = base_t.with_columns(Arc::new(schema));
                if matches!(kind, IndexKind::Double | IndexKind::Single) {
                    // A positional write on a class-less list keeps or
                    // extends it, while NULL deletes: `[[<-` one element,
                    // `[<-` any number of them. A classed list may run
                    // its own method, and a rebound operator may return
                    // anything, which proves nothing (#863).
                    let operator = if matches!(kind, IndexKind::Double) {
                        "[[<-"
                    } else {
                        "[<-"
                    };
                    let base_operator = self.resolves_to_base(operator, scope)
                        && !ops_chooser::operator_rebound(self, operator, scope);
                    let may_delete = crate::may_delete_element(&vt);
                    updated.length = match kind {
                        _ if !updated.class.is_classless() || !base_operator => Length::Unknown,
                        IndexKind::Single if may_delete => Length::Unknown,
                        _ => Length::lower_bound(
                            old.min_possible().saturating_sub(usize::from(may_delete)),
                        ),
                    };
                }
                scope.insert(base_name.clone(), updated);
                return true;
            }
            return false;
        };
        // Explicit `[[N]]` names collide with synthetic positional keys; clear
        // the schema instead of deleting or overwriting a positional slot.
        if crate::infer::construct::is_synthesized_list_slot_name(col) {
            let mut updated = base_t;
            updated.columns = None;
            updated.length = Length::Unknown;
            scope.insert(base_name.clone(), updated);
            return true;
        }
        // A named write on a list or data frame adds a field, or removes
        // one when the value is NULL; either moves the length with it.
        let presence = crate::name_presence(&base_t, col);
        // An opaque value may be NULL too, which would delete the field
        // instead of adding it.
        let may_be_null = crate::may_delete_element(&vt);
        let definitely_null = matches!(vt.mode, Mode::Null);
        let mut updated = base_t;
        if definitely_null {
            remove_column_with_length(&mut updated, col, presence);
        } else {
            updated = type_with_assigned_column(updated, col, vt);
            let absent = matches!(presence, crate::NamePresence::Absent);
            let floor = updated.length.min_possible();
            if may_be_null {
                // A NULL branch would remove the field instead; an absent
                // name makes that a no-op.
                let floor = if absent {
                    floor
                } else {
                    floor.saturating_sub(1)
                };
                updated.length = Length::lower_bound(floor);
            } else {
                extend_length_for_new_name(&mut updated, presence);
            }
        }
        scope.insert(base_name.clone(), updated);
        true
    }

    /// Infer subscript arguments of a replacement write. For classless base
    /// writes, R always forces subscripts; for classed or rebound methods, a
    /// method may leave its index promise unforced, so side effects join with
    /// the pre-write scope instead of overwriting unconditionally.
    fn infer_subscript_args(&mut self, args: &[Arg], always_forced: bool, scope: &mut Scope) {
        if always_forced {
            for argument in args {
                self.infer(&argument.value, scope);
            }
            return;
        }
        let mut evaluated = scope.clone();
        let mut names = HashSet::new();
        for argument in args {
            self.infer(&argument.value, &mut evaluated);
            binop::collect_condition_assignment_names(&argument.value, &mut names);
        }
        if evaluated.uncertainty.literal_values {
            scope.invalidate_literal_values();
        }
        scope.uncertainty.effects |= evaluated.uncertainty.effects;
        scope.uncertainty.unseen_rebinds |= evaluated.uncertainty.unseen_rebinds;
        // An unforced subscript may still run and swap bindings, dropping
        // scalar facts the frame asserted before the write.
        if evaluated.uncertainty.dynamic_bindings && !scope.uncertainty.dynamic_bindings {
            scope.invalidate_scalar_assertions();
        }
        scope.retain_scalar_assertions(|name| evaluated.scalar_asserted_bindings.contains(name));
        for name in names {
            if args.len() > 1 {
                // A dispatchable or rebound method with multiple subscripts may
                // force any subset in any order, so bindings mutated across
                // subscripts cannot retain pre-write or sequential-final types.
                scope.insert(name, RType::unknown());
            } else if let Some(after) = evaluated.get(&name) {
                let joined = match scope.get(&name) {
                    Some(before) => before.clone().join(after.clone()),
                    None => after.clone(),
                };
                scope.insert(name, joined);
            }
        }
    }

    /// Resolve a string literal or a base `c(...)` call whose every argument is
    /// a literal string (no dynamic expressions, named controls, or rebound `c`).
    fn exact_string_literals(&self, expr: &Expr, scope: &Scope) -> Option<Vec<String>> {
        match expr {
            Expr::String(value, _) => Some(vec![value.clone()]),
            Expr::Call { func, args, .. } => {
                let Expr::Ident { name, .. } = func.as_ref() else {
                    return None;
                };
                if !matches!(name.as_str(), "c" | "base::c")
                    || !self.resolves_to_base_lenient(name, scope)
                    || self
                        .call_head_binding(name, crate::semantic_lists::bare_name(name), scope)
                        .is_local()
                    || (name.starts_with("base::")
                        && self.literal_bindings_may_be_shadowed(
                            ["::", "`::`"],
                            &HashSet::new(),
                            scope,
                        ))
                    || args.iter().any(|arg| arg.name.is_some())
                {
                    return None;
                }
                let mut out = Vec::new();
                for arg in args {
                    out.extend(self.exact_string_literals(&arg.value, scope)?);
                }
                (!out.is_empty()).then_some(out)
            }
            _ => None,
        }
    }
}

/// Whether `ty` can be updated in place by base nested record subassignment
/// (`x$a$b <- v`, `x$a[i] <- v`). Plain lists, data frames, `NULL` (which R
/// promotes to a list), unknown values, and list-or-`NULL` unions are modeled;
/// atomic vectors and classed non-`data.frame` objects (including storage
/// proxies) are rejected so inner getter diagnostics fire and custom `$<-`
/// methods do not fabricate list schemas.
fn is_supported_nested_record_root(ty: &RType) -> bool {
    if ty.class.storage_proxy || (ty.class.has_known_class() && !ty.class.contains("data.frame")) {
        return false;
    }
    match ty.mode {
        Mode::List | Mode::Null | Mode::Opaque => true,
        Mode::Union => ty.members.as_ref().is_some_and(|members| {
            !members.is_empty()
                && members.iter().all(|member| {
                    matches!(member.mode, Mode::List | Mode::Null)
                        && !member.class.storage_proxy
                        && (!member.class.has_known_class() || member.class.contains("data.frame"))
                })
        }),
        _ => false,
    }
}

fn receiver_is_classless(ty: &RType) -> bool {
    !ty.class.storage_proxy
        && ty.class.is_classless()
        && match ty.mode {
            Mode::Union => ty.members.as_ref().is_some_and(|members| {
                !members.is_empty()
                    && members
                        .iter()
                        .all(|member| member.class.is_classless() && !member.class.storage_proxy)
            }),
            _ => true,
        }
}

fn invalidate_nested_plain_list_root(expr: &Expr, scope: &mut Scope) {
    let mut cursor = expr;
    while let Some(next) = match cursor {
        Expr::Index { base, .. } => Some(base.as_ref()),
        Expr::Call { args, .. } => args.first().map(|arg| &arg.value),
        _ => None,
    } {
        cursor = next;
    }
    if let Expr::Ident { name, .. } = cursor
        && let Some(mut root_type) = scope.get(name).cloned()
    {
        let mut changed = false;
        if (root_type.mode == Mode::List
            && (!root_type.class.contains("data.frame") || root_type.class.storage_proxy))
            || (root_type.mode == Mode::Environment && root_type.columns.is_some())
        {
            root_type.columns = None;
            if root_type.mode == Mode::List {
                root_type.length = Length::Unknown;
            }
            changed = true;
        }
        if clear_string_values_deep(&mut root_type) {
            changed = true;
        }
        if changed {
            scope.insert(name.clone(), root_type);
        }
    }
}

fn has_string_values_deep(ty: &RType) -> bool {
    ty.string_values.is_some()
        || ty.columns.as_ref().is_some_and(|schema| {
            schema
                .columns
                .iter()
                .any(|(_, c)| has_string_values_deep(c))
        })
        || ty
            .members
            .as_ref()
            .is_some_and(|members| members.iter().any(has_string_values_deep))
}

fn clear_string_values_deep(ty: &mut RType) -> bool {
    if !has_string_values_deep(ty) {
        return false;
    }
    ty.string_values = None;
    if let Some(schema) = &ty.columns
        && schema
            .columns
            .iter()
            .any(|(_, col_ty)| has_string_values_deep(col_ty))
    {
        let mut updated = (**schema).clone();
        for (_, col_ty) in &mut updated.columns {
            clear_string_values_deep(col_ty);
        }
        ty.columns = Some(Arc::new(updated));
    }
    if let Some(members) = &ty.members
        && members.iter().any(has_string_values_deep)
    {
        let updated: Vec<RType> = members
            .iter()
            .cloned()
            .map(|mut member| {
                clear_string_values_deep(&mut member);
                member
            })
            .collect();
        ty.members = Some(updated.into());
    }
    true
}

fn clear_string_values_on_target_root(expr: &Expr, scope: &mut Scope) {
    let mut cursor = expr;
    while let Some(next) = match cursor {
        Expr::Index { base, .. } => Some(base.as_ref()),
        Expr::Call { args, .. } => args.first().map(|arg| &arg.value),
        _ => None,
    } {
        cursor = next;
    }
    if let Expr::Ident { name, .. } = cursor
        && let Some(mut root_type) = scope.get(name).cloned()
        && clear_string_values_deep(&mut root_type)
    {
        scope.insert(name.clone(), root_type);
    }
}

fn remove_column_with_length(updated: &mut RType, field: &str, presence: crate::NamePresence) {
    if let Some(schema) = updated.columns.as_ref() {
        let mut schema = (**schema).clone();
        // Base R `$<- NULL` / `[[<- NULL` removes only the first matching name.
        if let Some(pos) = schema.columns.iter().position(|(name, _)| name == field) {
            schema.columns.remove(pos);
        }
        *updated = std::mem::replace(updated, RType::unknown()).with_columns(Arc::new(schema));
    }
    updated.length = match presence {
        crate::NamePresence::Present => match updated.length.exact() {
            Some(length) => crate::exact_length(length.saturating_sub(1)),
            None => Length::lower_bound(updated.length.min_possible().saturating_sub(1)),
        },
        crate::NamePresence::Absent => updated.length,
        // The name may exist, so the removal may or may not happen.
        crate::NamePresence::Unknown => {
            Length::lower_bound(updated.length.min_possible().saturating_sub(1))
        }
    };
}

fn extend_length_for_new_name(updated: &mut RType, presence: crate::NamePresence) {
    let floor = updated.length.min_possible();
    updated.length = match presence {
        crate::NamePresence::Absent => match updated.length.exact() {
            Some(length) => crate::exact_length(length.saturating_add(1)),
            None => Length::lower_bound(floor.saturating_add(1)),
        },
        crate::NamePresence::Present => updated.length,
        // The name may exist, so the length may stay or grow.
        crate::NamePresence::Unknown => Length::lower_bound(floor),
    };
}

/// Whether a language value occurs anywhere in the type: the value itself, a
/// union member, or a record field.
fn contains_language(ty: &RType) -> bool {
    ty.mode == Mode::Language
        || ty
            .members
            .as_ref()
            .is_some_and(|members| members.iter().any(contains_language))
        || ty
            .columns
            .as_ref()
            .is_some_and(|schema| schema.columns.iter().any(|(_, ty)| contains_language(ty)))
}
