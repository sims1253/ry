//! Slot checks for S4 classes the project defines: `new("A", slot = v)` and
//! `setClass()` generator names, `x@slot` reads, and `x@slot <- v` writes on
//! proven instances (#648, #1010).

use super::*;

impl Checker {
    /// Borrow the proven class chain of project class `class`, when nothing in
    /// the project can change which slots its instances carry or how `new()`
    /// and `@`/`@<-` treat them.
    pub(super) fn s4_class_chain(
        &self,
        class: &str,
        scope: &Scope,
    ) -> Option<crate::definitions::S4ClassChain<'_>> {
        if !self.s4_slots_allowed() {
            return None;
        }
        let chain = self.fn_table.functions.s4().class_chain(class)?;
        if chain.bare_head() && scope.has_open_search_path() {
            return None;
        }
        Some(chain)
    }

    /// RY090 for each `new("A", name = v)` or `Gen(name = v)` argument that
    /// names no slot of `A`: R's default `initialize` rejects it.
    pub(super) fn check_s4_new_slots(
        &mut self,
        class: &str,
        call_label: &str,
        args: &[Arg],
        class_index: Option<usize>,
        scope: &Scope,
    ) {
        // A dot-name such as `.Object` may replace the object, which then
        // takes the other names as its own slots.
        if self.discarding || scope.data_mask.is_some() || args.iter().any(replaces_object) {
            return;
        }
        let Some(chain) = self.s4_class_chain(class, scope) else {
            return;
        };
        let unknown: Vec<(&str, Span)> = args
            .iter()
            .enumerate()
            .filter_map(|(index, argument)| {
                if Some(index) == class_index {
                    return None;
                }
                let slot = argument.name.as_deref()?;
                if slot.is_empty() || slot.contains('\\') || chain.has_slot(slot) {
                    return None;
                }
                Some((slot, argument.span))
            })
            .collect();
        for (slot, span) in unknown {
            self.emit(
                Severity::Warning,
                span,
                "RY090",
                format!(
                    "unknown argument `{slot}` to `{call_label}`: class `{class}` has no slot `{slot}`"
                ),
            );
        }
    }

    /// `Gen(...)` on a proven top-level `Gen <- setClass("A", ...)` generator:
    /// check slot arguments like `new("A", ...)` and return an S4 instance.
    pub(super) fn infer_s4_generator_call(
        &mut self,
        original_name: &str,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if scope.data_mask.is_some()
            || original_name != semantic_name
            || original_name.contains("::")
        {
            return None;
        }
        let generator = semantic_argument_name(original_name);
        if scope.is_lexical_parameter(generator) {
            return None;
        }
        let uses = self.fn_table.r6.uses.get(generator)?;
        if uses.bindings != 1 || uses.modified || uses.replaced || uses.dynamic_writes {
            return None;
        }
        let (class, defining_path) = self.fn_table.functions.s4().generator_class(generator)?;
        // At top level of the defining file, the generator binding only
        // exists after its `Gen <- setClass(...)` statement has run.
        if scope.is_file_frame() && defining_path == self.path && scope.get(generator).is_none() {
            return None;
        }
        let class = class.to_string();
        self.s4_class_chain(&class, scope)?;
        // Generators forward `...` into `methods::new()`, where a `Class` or
        // partial-match tag (e.g. `Cl = "character"`) binds `new()`'s `Class`
        // formal and constructs a different class.
        let binds_class = args.iter().any(|arg| {
            arg.name
                .as_deref()
                .map(semantic_argument_name)
                .is_some_and(|name| !name.is_empty() && "Class".starts_with(name))
        });
        if binds_class
            || args.iter().any(|arg| {
                matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
                    || matches!(&arg.value, Expr::Unknown(_) | Expr::Missing(_))
            })
        {
            for argument in args {
                self.infer(&argument.value, scope);
            }
            return Some(RType::unknown());
        }
        for argument in args {
            self.infer(&argument.value, scope);
        }
        let label = format!("{generator}()");
        self.check_s4_new_slots(&class, &label, args, None, scope);
        let seeded = args
            .iter()
            .any(|argument| argument.name.is_none() || replaces_object(argument));
        let class_vector = if seeded {
            ClassVector::guard(&class)
        } else {
            ClassVector::s4_instance(&class)
        };
        Some(RType::unknown().with_class(class_vector))
    }

    /// RY060 for `x@name` when `x` holds a proven instance of a project
    /// class that has no slot `name`: R errors with "no slot of name".
    pub(super) fn check_s4_slot_read(
        &mut self,
        base: &Expr,
        receiver: &RType,
        receiver_origin: Option<&crate::value_origin::ValueOrigin>,
        args: &[Arg],
        scope: &Scope,
        span: Span,
    ) {
        self.check_s4_slot_access(base, receiver, receiver_origin, args, scope, span, false);
    }

    /// Infer the declared type of an S4 slot read `x@slot` when `x` is a proven
    /// instance of a project S4 class whose `setClass()` declares a concrete
    /// slot type (#1018).
    pub(super) fn infer_s4_slot_type(
        &self,
        receiver: &RType,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<RType> {
        if self.discarding || scope.data_mask.is_some() || !self.s4_slots_allowed() {
            return None;
        }
        let class = receiver.class.exact_s4_class()?;
        let slot = args.first().and_then(|argument| argument.name.as_deref())?;
        if slot.starts_with('.') || slot == "class" || slot.contains('\\') {
            return None;
        }
        let chain = self.s4_class_chain(class, scope)?;
        let declared = chain.slot_type(slot)?;
        self.s4_slot_class_to_rtype(declared)
    }

    fn s4_slot_class_to_rtype(&self, declared: &str) -> Option<RType> {
        match declared {
            "integer" => Some(RType::new(Mode::Integer, Length::Unknown)),
            "double" => Some(RType::new(Mode::Double, Length::Unknown)),
            "numeric" => Some(
                RType::new(Mode::Integer, Length::Unknown)
                    .join(RType::new(Mode::Double, Length::Unknown)),
            ),
            "character" => Some(RType::new(Mode::Character, Length::Unknown)),
            "logical" => Some(RType::new(Mode::Logical, Length::Unknown)),
            "complex" => Some(RType::new(Mode::Complex, Length::Unknown)),
            "raw" => Some(RType::new(Mode::Raw, Length::Unknown)),
            "list" => Some(RType::new(Mode::List, Length::Unknown)),
            "environment" => Some(RType::new(Mode::Environment, Length::Unknown)),
            "function" => Some(RType::new(Mode::Function, Length::Unknown)),
            "NULL" => Some(RType::new(Mode::Null, Length::Zero)),
            "data.frame" => Some(
                RType::new(Mode::List, Length::Unknown)
                    .with_class(ClassVector::guard("data.frame")),
            ),
            "ANY" => None,
            other if self.fn_table.functions.s4().class_chain(other).is_some() => {
                Some(RType::unknown().with_class(ClassVector::guard(other)))
            }
            _ => None,
        }
    }

    /// Infer the declared type of an S7 property read `x@prop` when `x` carries
    /// a proven project S7 class (#1018).
    pub(super) fn infer_s7_property_type(
        &self,
        receiver: &RType,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<RType> {
        if self.discarding || scope.data_mask.is_some() || !self.s4_slots_allowed() {
            return None;
        }
        let class = receiver.class.as_names().next()?;
        let prop = args.first().and_then(|argument| argument.name.as_deref())?;
        if prop.starts_with('.') || prop == "class" || prop.contains('\\') {
            return None;
        }
        self.fn_table.s7_operators.property_type(class, prop)
    }

    /// RY060 for `x@name <- v` when `x` holds a proven instance of a project
    /// class that has no slot `name`: R errors with "`name` is not a slot in
    /// class". Returns `Some(class)` when the write targets a declared slot of
    /// a proven class via built-in `@<-`, so the caller can retain the exact
    /// S4 instance class on `x`.
    pub(super) fn check_s4_slot_write(
        &mut self,
        base: &Expr,
        receiver: &RType,
        args: &[Arg],
        scope: &Scope,
        span: Span,
    ) -> Option<String> {
        let receiver_origin = self.value_origin_for_expr(base, scope);
        self.check_s4_slot_access(
            base,
            receiver,
            receiver_origin.as_ref(),
            args,
            scope,
            span,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn check_s4_slot_access(
        &mut self,
        base: &Expr,
        receiver: &RType,
        receiver_origin: Option<&crate::value_origin::ValueOrigin>,
        args: &[Arg],
        scope: &Scope,
        span: Span,
        is_write: bool,
    ) -> Option<String> {
        if self.discarding || scope.data_mask.is_some() {
            return None;
        }
        let Expr::Ident { name: object, .. } = base else {
            return None;
        };
        let object = semantic_argument_name(object);
        let class = receiver.class.exact_s4_class()?;
        let slot = args.first().and_then(|argument| argument.name.as_deref())?;
        // `.Data` and other dot-names may be data parts, `@class` reads the
        // class, and an escape spells the slot differently from its name.
        if slot.starts_with('.')
            || slot == "class"
            || slot.contains('\\')
            || scope.has_outward_binding(object)
        {
            return None;
        }
        let chain = self.s4_class_chain(class, scope)?;
        if chain.has_slot(slot) {
            return is_write.then(|| class.to_string());
        }
        if !is_write && chain.has_attribute(slot) {
            return None;
        }
        // `attr(x, "name") <- v` adds what `x@name` then reads, a replacement
        // method may do the same, and a probe such as `.hasSlot(x, "name")`
        // may guard the access. For writes, `x@name <- v` itself marks `x`
        // modified, so only replacement/dynamic/introspected uses silence it.
        let r6 = &self.fn_table.r6;
        if r6.probed.contains(slot)
            || r6.uses.get(object).is_some_and(|uses| {
                (!is_write && uses.modified)
                    || uses.replaced
                    || uses.dynamic_writes
                    || uses.introspected
            })
        {
            return None;
        }
        let mut related = Vec::new();
        if let Some(def) = chain.defining_class()
            && !def.source_path.is_empty()
        {
            related.push(
                crate::value_origin::ValueOrigin::s4_class(
                    &def.source_path,
                    def.definition_span,
                    class,
                )
                .to_related(),
            );
        }
        if let Some(origin) = receiver_origin {
            origin.push_related(&mut related);
        }
        self.emit_related(
            Severity::Error,
            span,
            "RY060",
            format!("no slot of name `{slot}` for this object of class `{class}`"),
            related,
        );
        None
    }
}

/// Whether a `new()` argument may replace the constructed object: a
/// dot-name such as `.Object`, whose object then takes the other names as
/// its own slots.
pub(super) fn replaces_object(argument: &Arg) -> bool {
    argument
        .name
        .as_deref()
        .is_some_and(|name| name.starts_with('.'))
}
