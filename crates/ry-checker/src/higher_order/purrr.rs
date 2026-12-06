//! purrr's formula and extractor callbacks, after ordinary callee resolution.
use super::*;

enum PluckIndex {
    Name(String),
    Position(usize),
}

/// Whether extracting an element from `ty` may dispatch an S3/S4/S7 method
/// (`[[`, `length`, `as.list`, `vec_proxy`, ...).
fn input_may_dispatch(ty: &RType) -> bool {
    let classless = ty.class.is_classless() && !ty.class.storage_proxy;
    !classless
        || (ty.mode == Mode::Union
            && ty
                .members
                .as_ref()
                .is_none_or(|members| members.iter().any(input_may_dispatch)))
}

/// Element type passed into a purrr formula callback, guarding classed,
/// unknown-class, and storage-proxy inputs whose `[[` method may return a
/// different type than storage mode suggests.
pub(super) fn purrr_callback_element_type(ty: &RType) -> RType {
    if input_may_dispatch(ty) {
        RType::unknown()
    } else {
        ty.element()
    }
}

/// A list's exact, current, locally constructed schema whose column count
/// agrees with its known length. Transformed lists (`setNames`, `rep`, `keep`)
/// and non-local schemas do not qualify.
fn exact_pluck_schema(input: &RType) -> Option<&ColumnSchema> {
    if input.mode != Mode::List || input_may_dispatch(input) {
        return None;
    }
    let schema = input
        .columns
        .as_ref()
        .filter(|schema| schema.complete && schema.locally_constructed)?;
    let length_matches = match input.length {
        Length::Zero => schema.columns.is_empty(),
        Length::One => schema.columns.len() == 1,
        Length::Known(n) => schema.columns.len() == n,
        _ => false,
    };
    length_matches.then_some(schema.as_ref())
}

impl Checker {
    /// Compare the selected declaration, so importFrom/import/library share
    /// provenance and an unrelated package's same-spelled map stays ordinary.
    pub(super) fn is_purrr_callback_call(&self, name: &str) -> bool {
        let Some(selected) = self.resolve_typeshed_sig_ref(name) else {
            return false;
        };
        self.package_typeshed("purrr")
            .and_then(|stub| stub.functions.get(crate::semantic_lists::bare_name(name)))
            .is_some_and(|signature| std::ptr::eq(selected, signature))
    }

    /// as_mapper reads a value, so a named spec must not borrow a function
    /// stub. Base apply's match.fun has different symbol fallback semantics.
    pub(super) fn purrr_callback_has_bound_spec(&self, callback: &Expr, scope: &Scope) -> bool {
        let Expr::Ident { name, .. } = self.unwrap_callback_identity(callback, scope) else {
            return false;
        };
        let callee = Callee::parse(name);
        !callee.is_qualified()
            && scope.get(callee.member()).is_some_and(|ty| {
                ty.mode != Mode::Function
                    && !(ty.mode == Mode::Union
                        && ty.members.as_ref().is_some_and(|members| {
                            !members.is_empty()
                                && members.iter().all(|member| member.mode == Mode::Function)
                        }))
            })
    }

    pub(super) fn purrr_formula_rhs<'a>(
        &self,
        callback: &'a Expr,
        scope: &Scope,
    ) -> Option<&'a Expr> {
        let Expr::Call { func, args, .. } = callback else {
            return None;
        };
        // Two-sided formulas and qualified `base::\`~\`` calls are not
        // convertible by purrr's `as_mapper()`. A masked `~` may build a
        // different object, even when its spelling looks like a formula.
        if !matches!(func.as_ref(), Expr::Ident { name, .. } if name == "~" || name == "`~`")
            || args.len() != 1
            || self.literal_bindings_may_be_shadowed(["~", "`~`"], &HashSet::new(), scope)
        {
            return None;
        }
        Some(&args[0].value)
    }

    pub(super) fn purrr_formula_scope(
        &self,
        scope: &Scope,
        types: &[RType],
        spec: &HigherOrderSpec,
        args: &[Arg],
        arg_types: &[RType],
        argument_match: &ArgumentMatch,
    ) -> Scope {
        let mut scope = scope.function_execution_scope();
        scope.insert_parameter("...", RType::unknown());
        let pmap_call = spec.callback_args == [CallbackArg::ElementsOfArg0];
        let pmap_schema = pmap_call
            .then(|| matched_argument_type(arg_types, argument_match, 0))
            .flatten()
            .and_then(exact_pluck_schema);
        // Without a known `.l` component count and names, forwarded positional
        // dot arguments cannot be assigned to `..2`/`..3`/... reliably.
        if pmap_call && pmap_schema.is_none() {
            for name in [".x", ".", ".y"] {
                scope.insert_parameter(name, RType::unknown());
            }
            return scope;
        }
        let mut positional = Vec::new();
        let mut aliases = HashMap::new();
        // pmap preserves component names. rlang's lambda formals are
        // (..., .x = ..1, .y = ..2, . = ..1), so these three exact names
        // bind directly and do not occupy a numbered dots position.
        let mut bind = |name: Option<&str>, ty: RType| {
            if let Some(name @ (".x" | ".y" | ".")) = name {
                aliases.insert(name.to_string(), ty);
            } else {
                positional.push(ty);
            }
        };
        for (index, ty) in types.iter().enumerate() {
            let name = pmap_schema
                .and_then(|schema| schema.columns.get(index))
                .map(|(name, _)| name.as_str());
            bind(name, ty.clone());
        }
        for (index, ty) in arg_types.iter().enumerate() {
            if argument_match.dots.is_some()
                && argument_match
                    .param_for_arg
                    .get(index)
                    .is_some_and(Option::is_none)
            {
                bind(args[index].name.as_deref(), ty.clone());
            }
        }
        if args.iter().any(|arg| self.is_forwarded_dots(arg)) {
            positional.iter_mut().for_each(|ty| *ty = RType::unknown());
            aliases.values_mut().for_each(|ty| *ty = RType::unknown());
        }
        for (name, index) in [(".x", 0), (".", 0), (".y", 1)] {
            let ty = aliases.remove(name).unwrap_or_else(|| {
                positional
                    .get(index)
                    .cloned()
                    .unwrap_or_else(RType::unknown)
            });
            scope.insert_parameter(name, ty);
        }
        scope.numbered_dots = Some(positional.into());
        scope
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn purrr_pluck_returns(
        &self,
        callback: &Expr,
        inputs: &[RType],
        spec: &HigherOrderSpec,
        args: &[Arg],
        arg_types: &[RType],
        argument_match: &ArgumentMatch,
        scope: &Scope,
    ) -> Option<Vec<RType>> {
        let path = self.purrr_pluck_path(callback, scope)?;
        // Forwarded dots may provide `.default` or `x`; deprecated `.null`
        // changes the fallback; a named `x` dot argument fills the generated
        // extractor's `x` formal before the mapped element does.
        if args.iter().enumerate().any(|(index, arg)| {
            self.is_forwarded_dots(arg)
                || arg.name.as_deref() == Some(".null")
                || (argument_match.dots.is_some()
                    && argument_match
                        .param_for_arg
                        .get(index)
                        .is_some_and(Option::is_none)
                    && arg.name.as_deref() == Some("x"))
        }) {
            return None;
        }
        // In `pmap_*`, component names match the extractor's `x` formal before
        // positional matching: a non-`x` named first component binds into `...`
        // (leaving a later unnamed component or dot to fill `x`), and a later
        // component named `x` binds directly to `x`. Without an exact `.l`
        // schema, component names are unknown.
        if spec.callback_args == [CallbackArg::ElementsOfArg0] {
            let outer =
                matched_argument_type(arg_types, argument_match, 0).and_then(exact_pluck_schema)?;
            let first_named_non_x = outer.columns.first().is_some_and(|(name, _)| {
                !crate::infer::construct::is_synthesized_list_slot_name(name) && name != "x"
            });
            if first_named_non_x || outer.columns.iter().skip(1).any(|(name, _)| name == "x") {
                return None;
            }
        }
        let default = args
            .iter()
            .position(|arg| arg.name.as_deref() == Some(".default"))
            .and_then(|index| arg_types.get(index))
            .cloned()
            .unwrap_or_else(|| RType::new(Mode::Null, Length::Zero));
        let input = inputs.first()?;
        if input_may_dispatch(input) {
            return None;
        }
        // Inspect exact outer schemas separately: element() discards
        // heterogeneous rows and may summarize an incomplete schema.
        if input.mode == Mode::List {
            let schema = exact_pluck_schema(input)?;
            let results = schema
                .columns
                .iter()
                .map(|(_, element)| pluck(element, &path, &default).unwrap_or_else(RType::unknown))
                .collect::<Vec<_>>();
            return Some(results);
        }
        pluck(&input.element(), &path, &default).map(|result| vec![result])
    }

    fn purrr_pluck_path(&self, callback: &Expr, scope: &Scope) -> Option<Vec<PluckIndex>> {
        if let Some(index) = pluck_index(callback) {
            return Some(vec![index]);
        }
        let Expr::Call { func, args, .. } = callback else {
            return None;
        };
        let Expr::Ident { name, .. } = func.as_ref() else {
            return None;
        };
        if !matches!(name.as_str(), "list" | "base::list" | "c" | "base::c")
            // Constructor inference uses the lenient base gate: a whole
            // purrr import alone must not make list()/c() opaque. Still
            // require the selected stub to be base's declaration.
            || !self.resolves_to_base_lenient(name, scope)
            || self
                .call_head_binding(name, crate::semantic_lists::bare_name(name), scope)
                .is_local()
            || (name.starts_with("base::")
                && self.literal_bindings_may_be_shadowed(["::", "`::`"], &HashSet::new(), scope))
            || !self.resolve_typeshed_sig_ref(name).is_some_and(|selected| {
                let bare = crate::semantic_lists::bare_name(name);
                self.typeshed
                    .functions
                    .get(bare)
                    .into_iter()
                    .chain(
                        self.package_typeshed("base")
                            .and_then(|stub| stub.functions.get(bare)),
                    )
                    .any(|base| std::ptr::eq(selected, base))
            })
        {
            return None;
        }
        let is_c = crate::semantic_lists::bare_name(name) == "c";
        // `c()` controls (`recursive`, `use.names`, and partial prefixes) are
        // not path steps; leave named `c()` arguments unmodeled.
        if is_c && args.iter().any(|arg| arg.name.is_some()) {
            return None;
        }
        let path = args
            .iter()
            .map(|arg| pluck_index(&arg.value))
            .collect::<Option<Vec<_>>>()?;
        // Mixed c() arguments coerce to character. list() keeps each index's
        // mode. Leave coercion and computed/function indices unmodeled.
        if is_c
            && path
                .iter()
                .any(|index| matches!(index, PluckIndex::Name(_)))
            && path
                .iter()
                .any(|index| matches!(index, PluckIndex::Position(_)))
        {
            return None;
        }
        if is_c && path.is_empty() {
            return None; // c() is NULL, not an empty list extractor.
        }
        Some(path)
    }
}

fn pluck_index(expr: &Expr) -> Option<PluckIndex> {
    match expr {
        Expr::String(name, _) => Some(PluckIndex::Name(name.clone())),
        Expr::Integer(index, _) if *index > 0 => {
            usize::try_from(*index).ok().map(PluckIndex::Position)
        }
        Expr::Double(index, _)
            if index.is_finite()
                && *index >= 1.0
                && index.fract() == 0.0
                && *index < usize::MAX as f64 =>
        {
            Some(PluckIndex::Position(*index as usize))
        }
        _ => None,
    }
}

/// Absence is established only by a complete, current schema or a known vector
/// length. An open schema, unknown receiver, or classed value never implies absence.
fn pluck(input: &RType, path: &[PluckIndex], default: &RType) -> Option<RType> {
    let mut current = input.clone();
    for index in path {
        let input = &current;
        if input.mode == Mode::Null {
            return Some(default.clone());
        }
        if input_may_dispatch(input) {
            return None;
        }
        let selected = match input.mode {
            Mode::List => {
                let schema = exact_pluck_schema(input)?;
                let value = match index {
                    // Synthetic positional keys are not actual R names.
                    PluckIndex::Name(name)
                        if crate::infer::construct::is_synthesized_list_slot_name(name)
                            || name.is_empty() =>
                    {
                        return None;
                    }
                    PluckIndex::Name(name) => schema
                        .columns
                        .iter()
                        .find(|(key, _)| {
                            key == name
                                && !crate::infer::construct::is_synthesized_list_slot_name(key)
                        })
                        .map(|(_, value)| value.clone()),
                    PluckIndex::Position(index) => schema
                        .columns
                        .get(index - 1)
                        .map(|(_, value)| value.clone()),
                };
                match value {
                    Some(value) => value,
                    None => return Some(default.clone()),
                }
            }
            Mode::Logical
            | Mode::Integer
            | Mode::Double
            | Mode::Complex
            | Mode::Character
            | Mode::Raw => {
                let PluckIndex::Position(index) = index else {
                    return None; // Atomic names are not represented by this schema.
                };
                let length = match input.length {
                    Length::Zero => 0,
                    Length::One => 1,
                    Length::Known(length) => length,
                    _ => return None,
                };
                if *index > length {
                    return Some(default.clone());
                }
                input.element()
            }
            _ => return None,
        };
        current = selected;
    }
    Some(if current.mode == Mode::Null {
        default.clone()
    } else {
        current
    })
}
