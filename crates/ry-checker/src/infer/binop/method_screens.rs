use super::*;

impl Checker {
    pub(super) fn method_screens(&self) -> &MethodScreens {
        self.method_screens.get_or_init(|| MethodScreens {
            comparison: self.project_defines_method(|generic| {
                matches!(generic, "Ops" | "<" | "<=" | ">" | ">=" | "==" | "!=")
            }),
            scalar_proof: self.scan_scalar_proof_methods(),
            length_s3: self.scan_untrusted_length_method(),
            frame_effect: crate::semantic_lists::FRAME_EFFECT_DISPATCH_GENERICS
                .iter()
                .copied()
                .filter(|wanted| self.project_defines_method(|generic| generic == *wanted))
                .collect(),
            arithmetic: self.scan_arithmetic_methods(),
            s4_slots_allowed: self.scan_s4_slots_allowed(),
        })
    }

    pub(in crate::infer) fn s4_slots_allowed(&self) -> bool {
        self.method_screens().s4_slots_allowed
    }

    fn scan_s4_slots_allowed(&self) -> bool {
        let table = &self.fn_table;
        if table.may_install_bindings || table.has_escaped_slot_names || table.r6.runtime_dispatch {
            return false;
        }
        // A project binding of a name the class definition, construction or
        // slot lookup relies on, or of an `@`/`@<-` method.
        if table.r6.uses.iter().any(|(name, uses)| {
            (uses.bindings > 0 || uses.dynamic_writes)
                && crate::semantic_lists::is_s4_slot_helper(name)
        }) {
            return false;
        }
        // Any mention of these may register an initializer by another name
        // (`register <- setMethod; register("initialize", ...)`) or write an
        // attribute that `@` then reads (`setattr(x, "name", v)`).
        if table.r6.probed.iter().any(|name| {
            matches!(
                crate::semantic_lists::bare_name(name),
                "initialize"
                    | "setattr"
                    | "attr<-"
                    | "attributes<-"
                    | "mostattributes<-"
                    | "slot<-"
            )
        }) {
            return false;
        }
        let s4 = table.functions.s4();
        // A project `initialize`, `@`, or `@<-` method may accept other
        // arguments, return any object, or intercept slot access.
        s4.instances_exact() && !s4.defines_method(|generic| matches!(generic, "@" | "@<-"))
    }

    pub(in crate::infer) fn project_defines_comparison_method(&self) -> bool {
        self.method_screens().comparison
    }

    /// Whether the project or its imports define a method for `generic`, one
    /// of the generics an audited inert call may dispatch (call_effect.rs).
    pub(in crate::infer) fn project_defines_frame_effect_method(&self, generic: &str) -> bool {
        self.method_screens().frame_effect.contains(generic)
    }

    /// A scalar fact relies on base `length`, comparisons, indexing, and the
    /// safe calls that may run before its use. A project or imported S3/S4
    /// method for any of them could lie about the length or run arbitrary
    /// code, so such a project gets no scalar facts at all.
    pub(in crate::infer) fn project_defines_scalar_proof_method(&self) -> bool {
        self.method_screens().scalar_proof
    }

    fn scan_scalar_proof_methods(&self) -> bool {
        self.project_defines_method(|generic| {
            crate::semantic_lists::SCALAR_FACT_SAFE_CALLS.contains(&generic)
                || crate::semantic_lists::OPERATORS.contains(&generic)
                || matches!(
                    generic,
                    "Ops"
                        | "Arith"
                        | "Compare"
                        | "Logic"
                        | "!"
                        | "&"
                        | "|"
                        | "length"
                        | "["
                        | "[["
                        | "$"
                )
        })
    }

    pub(in crate::infer) fn project_defines_method(&self, generic: impl Fn(&str) -> bool) -> bool {
        self.fn_table.functions.s4().defines_method(&generic)
            || self.project_defines_s3_method(generic)
    }

    /// Whether the analyzed sources define an S3 or S4 method for an
    /// arithmetic operator or its group generics, which could return any
    /// value, a closure included.
    fn scan_arithmetic_methods(&self) -> bool {
        let arithmetic = |generic: &str| {
            matches!(
                generic,
                "Ops" | "Arith" | "+" | "-" | "*" | "/" | "^" | "%%" | "%/%"
            )
        };
        // A dynamic `registerS3method()`/`.S3method()` call, in a load hook
        // or anywhere else, may register an arithmetic method under a
        // generic ry does not record.
        // The package's own NAMESPACE `S3method()` entries, including the
        // three-argument alias form, arrive as external methods.
        !self.fn_table.registered_s3_methods.is_empty()
            || self.fn_table.r6.runtime_dispatch
            || self
                .external_s3_methods
                .iter()
                .any(|(name, _)| arithmetic(name))
            || ["registerS3method", ".S3method"]
                .iter()
                .any(|helper| self.fn_table.call_sites.contains_key(*helper))
            || self.fn_table.functions.s4().may_register_method(arithmetic)
            || self
                .fn_table
                .s3_methods
                .keys()
                .any(|(name, _)| arithmetic(name))
            || self
                .fn_table
                .functions
                .names()
                .any(|name| is_arithmetic_method_name(semantic_argument_name(name)))
            || self
                .fn_table
                .known_vars
                .iter()
                .chain(&self.fn_table.callable_vars)
                .any(|name| is_arithmetic_method_name(semantic_argument_name(name)))
            || self.fn_table.r6.uses.iter().any(|(name, uses)| {
                (uses.bindings > 0 || uses.dynamic_writes) && is_arithmetic_method_name(name)
            })
            // `importFrom(pkg, "Ops.tag")` or a whole-package import may
            // bind a method from another package.
            || self
                .imported_from
                .keys()
                .any(|name| is_arithmetic_method_name(name))
            || self
                .external_bindings
                .iter()
                .any(|name| is_arithmetic_method_name(name))
    }

    fn project_defines_s3_method(&self, generic: impl Fn(&str) -> bool) -> bool {
        // A method name is a known generic, a dot, and a non-empty class that
        // may itself contain dots (`length.foo.bar`, `is.na.foo`).
        let named = |name: &str| {
            name.match_indices('.')
                .any(|(dot, _)| dot + 1 < name.len() && generic(&name[..dot]))
        };
        self.fn_table
            .s3_methods
            .keys()
            .any(|(name, _)| generic(name))
            || self
                .external_s3_methods
                .iter()
                .any(|(name, _)| generic(name))
            || self.fn_table.functions.names().any(|name| named(name))
            || self.imported_from.keys().any(|name| named(name))
            || self.external_bindings.iter().any(|name| named(name))
    }

    /// The first `length.<class>` S3 method registered, defined, or
    /// imported by the project that may report a length other than the
    /// storage length, so a value of unknown class could dispatch `length`
    /// away from base semantics. A project definition whose whole body is
    /// `length(unclass(x))` reports the storage length and is skipped
    /// (#701). The equality guard's documented boundary
    /// (docs/scalar-guards.md) is S3 `length.*` methods; S4 methods gate
    /// only the stricter `stopifnot` facts.
    fn scan_untrusted_length_method(&self) -> Option<LengthMethod> {
        let method = |name: &&String| {
            name.strip_prefix("length.")
                .is_some_and(|class| !class.is_empty())
        };
        let functions = &self.fn_table.functions;
        // A registration may have no project definition to read; it is then
        // untrusted and named without a location.
        let registered = self
            .fn_table
            .s3_methods
            .keys()
            .chain(&self.external_s3_methods)
            .filter(|(generic, _)| generic == "length")
            .map(|(_, class)| {
                self.external_s3_method_functions
                    .get(&("length".to_string(), class.clone()))
                    .cloned()
                    .unwrap_or_else(|| format!("length.{class}"))
            });
        let defined: std::collections::BTreeSet<String> = functions
            .names()
            .filter(method)
            .cloned()
            .chain(registered)
            .collect();
        let imported = self
            .imported_from
            .keys()
            .chain(&self.external_bindings)
            .filter(method)
            .min()
            .map(|name| LengthMethod {
                name: name.clone(),
                definition: None,
            });
        // The method body runs in its own frame under the namespace, not in
        // any guard's scope, so only project-level bindings can mask these
        // names. `known_vars` also holds the unquoted name of a quoted
        // binding such as `` `unclass` <- ``, which `resolves_to_base_lenient`
        // matches only by raw spelling.
        let base = |name: &str| {
            !self.fn_table.known_vars.contains(name)
                && !self.fn_table.has_escaped_binding_names
                && self.resolves_to_base_lenient(name, &Scope::default())
        };
        defined
            .into_iter()
            .find_map(|name| {
                let function = functions.live_named(&name);
                let reports_storage_length = function.is_some_and(|function| {
                    functions.has_single_definition(&name)
                        && body_is_storage_length(function)
                        && base("length")
                        && base("unclass")
                });
                (!reports_storage_length).then(|| LengthMethod {
                    definition: function.map(|function| crate::Related {
                        path: function.source_path.clone(),
                        span: function.definition_span,
                        message: format!("`{name}` is defined here"),
                    }),
                    name,
                })
            })
            .or(imported)
    }
}

/// Whether a one-formal function's whole body is `length(unclass(x))` on
/// that formal, which reports what base `length` would without the method.
pub(crate) fn body_is_storage_length(function: &UserFn) -> bool {
    fn single(body: &[Stmt]) -> Option<&Expr> {
        match body {
            [Stmt::Expr(Expr::Block { body, .. })] => single(body),
            [Stmt::Expr(expr)] => Some(expr),
            _ => None,
        }
    }
    fn call_on<'a>(expr: &'a Expr, head: &str) -> Option<&'a Expr> {
        match expr {
            Expr::Call { func, args, .. } if ident_name(func) == Some(head) && args.len() == 1 => {
                Some(&args[0].value)
            }
            _ => None,
        }
    }
    let [formal] = &*function.source_params else {
        return false;
    };
    !matches!(formal.name.as_str(), "..." | "length" | "unclass")
        && single(&function.body)
            .and_then(|expr| call_on(expr, "length"))
            .and_then(|expr| call_on(expr, "unclass"))
            .is_some_and(|expr| matches!(expr, Expr::Ident { name, .. } if *name == formal.name))
}

/// A project or imported `length.<class>` method that may make
/// `length(x) == 1` hold for a longer object.
#[derive(Debug, Clone)]
pub(crate) struct LengthMethod {
    pub(super) name: String,
    /// Where the project defines it, when it does.
    pub(super) definition: Option<crate::Related>,
}

/// Whether `name` spells an S3 method for an arithmetic operator or group
/// generic (`Ops.*`, `Arith.*`, `+.*`, ...).
pub(crate) fn is_arithmetic_method_name(name: &str) -> bool {
    name.match_indices('.').any(|(dot, _)| {
        dot + 1 < name.len()
            && matches!(
                &name[..dot],
                "Ops" | "Arith" | "+" | "-" | "*" | "/" | "^" | "%%" | "%/%"
            )
    })
}

/// Whether the project or its imports define methods that the scalar
/// proofs depend on. Computed once per collected table.
#[derive(Debug, Clone)]
pub(crate) struct MethodScreens {
    pub(super) comparison: bool,
    pub(super) scalar_proof: bool,
    pub(super) length_s3: Option<LengthMethod>,
    pub(super) frame_effect: FxSet<&'static str>,
    pub(super) arithmetic: bool,
    pub(super) s4_slots_allowed: bool,
}
