//! Slot checks for S4 classes the project defines: `new("A", slot = v)`
//! names and `x@slot` reads on a proven instance (#648).

use super::*;

impl Checker {
    /// The complete slots and prototype attributes of project class
    /// `class`, when nothing in the
    /// project can change which slots its instances carry or how `new()`
    /// and `@` treat them.
    pub(super) fn s4_class_shape(
        &self,
        class: &str,
        scope: &Scope,
    ) -> Option<crate::definitions::S4Shape> {
        let table = &self.fn_table;
        if table.may_install_bindings || table.has_escaped_slot_names || table.r6.runtime_dispatch {
            return None;
        }
        // A project binding of a name the class definition, construction or
        // slot lookup relies on, or of an `@` method.
        if table.r6.uses.iter().any(|(name, uses)| {
            (uses.bindings > 0 || uses.dynamic_writes)
                && crate::semantic_lists::is_s4_slot_helper(name)
        }) {
            return None;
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
            return None;
        }
        let s4 = table.functions.s4();
        // A project `initialize` method may accept other arguments and
        // return any object.
        if !s4.instances_exact() {
            return None;
        }
        let shape = s4.class_shape(class)?;
        if shape.bare_head && scope.has_open_search_path() {
            return None;
        }
        Some(shape)
    }

    /// RY090 for each `new("A", name = v)` argument that names no slot of
    /// `A`: R's default `initialize` rejects it.
    pub(super) fn check_s4_new_slots(
        &mut self,
        class: &str,
        slots: &FxSet<String>,
        args: &[Arg],
        class_index: usize,
        scope: &Scope,
    ) {
        // A dot-name such as `.Object` may replace the object, which then
        // takes the other names as its own slots.
        if self.discarding || scope.data_mask.is_some() || args.iter().any(replaces_object) {
            return;
        }
        for (index, argument) in args.iter().enumerate() {
            let Some(tag) = argument.name.as_deref() else {
                continue;
            };
            let slot = semantic_argument_name(tag);
            if index == class_index
                || slot.is_empty()
                || slot.contains('\\')
                || slots.contains(slot)
            {
                continue;
            }
            self.emit(
                Severity::Warning,
                argument.span,
                "RY090",
                format!("unknown argument `{tag}` to `new(\"{class}\")`: class `{class}` has no slot `{slot}`"),
            );
        }
    }

    /// RY060 for `x@name` when `x` holds a proven instance of a project
    /// class that has no slot `name`: R errors with "no slot of name".
    pub(super) fn check_s4_slot_read(
        &mut self,
        base: &Expr,
        receiver: &RType,
        args: &[Arg],
        scope: &Scope,
        span: Span,
    ) {
        if self.discarding || scope.data_mask.is_some() {
            return;
        }
        let Expr::Ident { name: object, .. } = base else {
            return;
        };
        let object = semantic_argument_name(object);
        let Some(class) = receiver.class.exact_s4_class() else {
            return;
        };
        let Some(slot) = args.first().and_then(|argument| argument.name.as_deref()) else {
            return;
        };
        let slot = semantic_argument_name(slot);
        // `.Data` and other dot-names may be data parts, `@class` reads the
        // class, and an escape spells the slot differently from its name.
        if slot.starts_with('.')
            || slot == "class"
            || slot.contains('\\')
            || scope.has_outward_binding(object)
        {
            return;
        }
        let Some(shape) = self.s4_class_shape(class, scope) else {
            return;
        };
        if shape.slots.contains(slot) || shape.attributes.contains(slot) {
            return;
        }
        // `attr(x, "name") <- v` adds what `x@name` then reads, a replacement
        // method may do the same, and a probe such as `.hasSlot(x, "name")`
        // may guard the read.
        let r6 = &self.fn_table.r6;
        if r6.probed.contains(slot)
            || r6.uses.get(object).is_some_and(|uses| {
                uses.modified || uses.replaced || uses.dynamic_writes || uses.introspected
            })
        {
            return;
        }
        self.emit(
            Severity::Error,
            span,
            "RY060",
            format!("no slot of name `{slot}` for this object of class `{class}`"),
        );
    }
}

/// Whether a `new()` argument may replace the constructed object: a
/// dot-name such as `.Object`, whose object then takes the other names as
/// its own slots.
pub(super) fn replaces_object(argument: &Arg) -> bool {
    argument
        .name
        .as_deref()
        .is_some_and(|name| semantic_argument_name(name).starts_with('.'))
}
