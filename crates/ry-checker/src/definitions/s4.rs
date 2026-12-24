//! S4 method selection: which project method a generic call provably reaches.
//!
//! A method is selected only under one of two proofs. Every other call
//! that project methods may answer is [`S4Selection::Uncertain`].
//!
//! - exact: every dispatch position has an exactly known class (or is
//!   missing) and one method's signature names exactly those classes. R's
//!   total distance is then zero, and an equal competitor would need the
//!   same signature, which `setMethod` replaces.
//! - receiver-only: every method has `ANY` after the first position, and
//!   one method names the receiver's exact class.
//!
//! An exactly known class comes only from the argument expression itself:
//! a `new("A")` call proven to reach `methods::new`, or a plain atomic
//! literal. No class inheritance is modeled, so an absent relation never
//! excludes a method.

use super::{Callee, Definitions};
use crate::infer::match_arguments;
use crate::semantic_lists::LITERAL_CLASSES;
use crate::{FxMap, FxSet, UserFn};
use ry_core::ast::{Arg, Expr};
use ry_core::types::{ClassVector, RType};
use ry_typeshed::ParamSpec;

/// Every S4 generic and method registration the project makes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct S4Inventory {
    generics: FxMap<String, S4Generic>,
    /// Some registration may not mean what it spells (a computed generic
    /// name, or a masked registration helper).
    all_incomplete: bool,
    /// A registration with a computed generic name may belong to any
    /// generic, including one with no recorded entry.
    computed_name: bool,
    /// Top-level `setClass()` calls whose slots and superclasses are literal.
    classes: FxMap<String, S4Class>,
    /// Top-level `Gen <- setClass("A", ...)` bindings: generator name -> (class name, defining path).
    generators: FxMap<String, (String, String)>,
    /// Per class name, every call anywhere that defines or changes it
    /// (`setClass`, `setValidity`, `removeClass`, ...).
    class_definitions: FxMap<String, u32>,
    /// A class-defining call names its class by a computed value, or code
    /// mentions a class-defining function without calling it
    /// (`do.call("setClass", ...)`).
    computed_class: bool,
}

/// Source location of a top-level `setClass()` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClassDefinitionRef {
    pub(crate) path: String,
    pub(crate) span: ry_core::Span,
}

/// What a top-level `setClass()` call with literal arguments declares.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct S4Class {
    /// Own slot names.
    pub(crate) slots: Vec<String>,
    /// Declared S4 class string for each typed slot (`slots = c(x = "numeric")`, #1018).
    pub(crate) slot_types: FxMap<String, String>,
    /// Prototype entries: instances carry them as attributes, which `@`
    /// reads, but `new()` accepts only slots.
    pub(crate) attributes: Vec<String>,
    /// Direct superclasses, `VIRTUAL` excluded.
    pub(crate) contains: Vec<String>,
    /// Whether the class definition uses a bare `setClass`, `representation`,
    /// `prototype`, `list`, or `c` head that an open search path could mask.
    pub(crate) bare_head: bool,
    /// Source location of the defining `setClass()` call, when recorded.
    pub(crate) definition: Option<ClassDefinitionRef>,
}

/// What a proven class chain declares for its instances.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct S4Shape {
    /// Slots `new()` accepts by name.
    pub(crate) slots: FxSet<String>,
    /// Prototype attributes `@` can also read.
    pub(crate) attributes: FxSet<String>,
    /// Whether any class in the chain used a bare `setClass`, `representation`,
    /// `prototype`, `list`, or `c` head.
    pub(crate) bare_head: bool,
}

/// Borrowed class chain for a proven project S4 class, avoiding per-check
/// `S4Shape` allocation.
#[derive(Clone, Debug)]
pub(crate) struct S4ClassChain<'a> {
    classes: Vec<&'a S4Class>,
}

impl S4ClassChain<'_> {
    pub(crate) fn has_slot(&self, slot: &str) -> bool {
        self.classes
            .iter()
            .any(|class| class.slots.iter().any(|s| s == slot))
    }

    /// Declared S4 class string for `slot` on the most-specific class in the
    /// chain that declares it (#1018).
    pub(crate) fn slot_type(&self, slot: &str) -> Option<&str> {
        self.classes
            .iter()
            .find_map(|class| class.slot_types.get(slot).map(String::as_str))
    }

    pub(crate) fn has_attribute(&self, attribute: &str) -> bool {
        self.classes
            .iter()
            .any(|class| class.attributes.iter().any(|a| a == attribute))
    }

    pub(crate) fn bare_head(&self) -> bool {
        self.classes.iter().any(|class| class.bare_head)
    }

    /// The concrete class whose `setClass()` call anchors this chain.
    pub(crate) fn defining_class(&self) -> Option<&S4Class> {
        self.classes.first().copied()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct S4Generic {
    decl: GenericDecl,
    /// In registration order: a later identical signature replaces an earlier one.
    methods: Vec<S4Method>,
    /// Some registration's signature could not be interpreted.
    incomplete: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum GenericDecl {
    /// No recognized `setGeneric` with a definition: the implicit generic of
    /// an existing function.
    #[default]
    Absent,
    /// `setGeneric` with a literal forwarding definition. `signature` is the
    /// declared dispatch order, every entry a formal other than `...`.
    Literal {
        formals: Vec<String>,
        signature: Vec<String>,
    },
    /// A declaration whose formals, signature, or result are not established.
    Opaque,
}

#[derive(Clone, Debug, PartialEq)]
struct S4Method {
    /// Authored entries, all positional or all named by formal.
    entries: Vec<(Option<String>, String)>,
    /// The definition's binding in [`Definitions`]; `None` for a definition
    /// that is not a function literal.
    function: Option<String>,
}

/// One call of a possible generic, after aliasing.
pub(crate) struct S4Call<'a> {
    pub(crate) head: Callee<'a>,
    pub(crate) own_package: Option<&'a str>,
    pub(crate) args: &'a [Arg],
    pub(crate) arg_types: &'a [RType],
    /// Per actual: the expression is a `new()` call whose head is proven to
    /// be `methods::new`, the only producer of an exactly known class.
    pub(crate) instances: &'a [bool],
    /// The formals of the base function of this name, if any.
    pub(crate) core_formals: Option<&'a [ParamSpec]>,
}

pub(crate) enum S4Selection<'a> {
    /// R provably dispatches to this method.
    Method(&'a UserFn),
    /// A project method may answer the call; its result is unknown.
    Uncertain,
    /// No project method can be shown to apply: later stages decide.
    NoCandidate,
}

impl S4Inventory {
    pub(crate) fn declare_generic(&mut self, name: &str, decl: GenericDecl) {
        let generic = self.generics.entry(name.to_string()).or_default();
        generic.decl = merge_decl(&generic.decl, &decl);
    }

    /// Record a `setMethod`; `entries` is `None` when its signature could
    /// not be interpreted.
    pub(crate) fn register_method(
        &mut self,
        generic: &str,
        entries: Option<Vec<(Option<String>, String)>>,
        function: Option<String>,
    ) {
        let generic = self.generics.entry(generic.to_string()).or_default();
        match entries {
            Some(entries) => generic.methods.push(S4Method { entries, function }),
            None => generic.incomplete = true,
        }
    }

    /// Whether `new("A")` returns an instance of exactly `A`: a project
    /// `initialize` method may return any object.
    pub(crate) fn instances_exact(&self) -> bool {
        !self.defines_method(|generic| generic == "initialize")
    }

    /// Record a `setMethod`/`setGeneric` whose generic name is computed.
    pub(crate) fn mark_computed_name(&mut self) {
        self.computed_name = true;
        self.all_incomplete = true;
    }

    pub(crate) fn mark_all_incomplete(&mut self) {
        self.all_incomplete = true;
    }

    /// Whether a registration may bind a generic function named `name` in
    /// the package. `setGeneric` assigns the generic, and `setMethod` needs
    /// an existing function, so every recorded name is a function.
    pub(crate) fn may_bind_generic(&self, name: &str) -> bool {
        self.computed_name || self.generics.contains_key(name)
    }

    /// Generics that register `fn_name` as one of their S4 methods.
    pub(crate) fn generics_for_method<'a, 'b>(
        &'a self,
        fn_name: &'b str,
    ) -> impl Iterator<Item = &'a str> + 'a
    where
        'b: 'a,
    {
        self.generics.iter().filter_map(move |(generic, info)| {
            info.methods
                .iter()
                .any(|method| method.function.as_deref() == Some(fn_name))
                .then_some(generic.as_str())
        })
    }

    /// Whether the project registers a method, interpretable or not, for a
    /// generic `generic` accepts.
    pub(crate) fn defines_method(&self, generic: impl Fn(&str) -> bool) -> bool {
        self.all_incomplete
            || self.generics.iter().any(|(name, entry)| {
                (entry.incomplete || !entry.methods.is_empty()) && generic(name)
            })
    }

    /// Record a top-level `setClass()` whose slots and superclasses are
    /// literal. [`Self::note_class_definition`] still counts the call.
    pub(crate) fn declare_class(&mut self, name: &str, class: S4Class) {
        self.classes.insert(name.to_string(), class);
    }

    /// Record a top-level `binding <- setClass("class", ...)` generator and the
    /// path of the file that declares it.
    pub(crate) fn declare_generator(&mut self, binding: &str, class: &str, path: &str) {
        self.generators
            .insert(binding.to_string(), (class.to_string(), path.to_string()));
    }

    /// The `(class_name, defining_path)` of a top-level `binding <- setClass(...)` generator.
    pub(crate) fn generator_class(&self, binding: &str) -> Option<(&str, &str)> {
        self.generators
            .get(binding)
            .map(|(class, path)| (class.as_str(), path.as_str()))
    }

    /// Whether some literal top-level `setClass()` declares a class.
    pub(crate) fn declares_classes(&self) -> bool {
        !self.classes.is_empty()
    }

    /// Count a call that defines or changes class `name`; `None` when the
    /// name is computed.
    pub(crate) fn note_class_definition(&mut self, name: Option<&str>) {
        match name {
            Some(name) => *self.class_definitions.entry(name.to_string()).or_default() += 1,
            None => self.computed_class = true,
        }
    }

    /// Borrow the proven class chain of `name`: its one defining call is a
    /// literal top-level `setClass()`, and so is every superclass's. `None`
    /// when any class in the chain may be defined differently at run time
    /// or extends a class from outside the project.
    pub(crate) fn class_chain(&self, name: &str) -> Option<S4ClassChain<'_>> {
        let mut classes = Vec::new();
        let mut pending = vec![name];
        let mut seen = FxSet::default();
        while let Some(class_name) = pending.pop() {
            if !seen.insert(class_name) {
                continue;
            }
            if self.computed_class || self.class_definitions.get(class_name) != Some(&1) {
                return None;
            }
            let class = self.classes.get(class_name)?;
            classes.push(class);
            pending.extend(class.contains.iter().map(String::as_str));
        }
        Some(S4ClassChain { classes })
    }

    /// The complete slot set of class `name`, materialized from
    /// [`Self::class_chain`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn class_shape(&self, name: &str) -> Option<S4Shape> {
        let chain = self.class_chain(name)?;
        let mut shape = S4Shape::default();
        for class in chain.classes {
            shape.slots.extend(class.slots.iter().cloned());
            shape.attributes.extend(class.attributes.iter().cloned());
            shape.bare_head |= class.bare_head;
        }
        Some(shape)
    }

    /// Whether the project may register a method for a generic `generic`
    /// accepts: a recorded registration or one with a computed generic
    /// name. A masked registration helper alone adds no generic, so unlike
    /// [`Self::defines_method`] it does not count.
    pub(crate) fn may_register_method(&self, generic: impl Fn(&str) -> bool) -> bool {
        self.computed_name
            || self.generics.iter().any(|(name, entry)| {
                (entry.incomplete || !entry.methods.is_empty()) && generic(name)
            })
    }

    /// Merge a later file's registrations after this table's. Each collected
    /// file's inventory must be appended at most once: `class_definitions`
    /// sums per-file counts and `generics.methods` appends in registration
    /// order.
    pub(crate) fn append(&mut self, later: &S4Inventory) {
        debug_assert!(
            !std::ptr::eq(self, later),
            "S4Inventory::append must not merge an inventory into itself"
        );
        self.all_incomplete |= later.all_incomplete;
        self.computed_name |= later.computed_name;
        self.computed_class |= later.computed_class;
        for (name, class) in &later.classes {
            self.classes.insert(name.clone(), class.clone());
        }
        for (binding, class) in &later.generators {
            self.generators.insert(binding.clone(), class.clone());
        }
        for (name, count) in &later.class_definitions {
            *self.class_definitions.entry(name.clone()).or_default() += count;
        }
        for (name, entry) in &later.generics {
            let generic = self.generics.entry(name.clone()).or_default();
            generic.decl = merge_decl(&generic.decl, &entry.decl);
            generic.methods.extend(entry.methods.iter().cloned());
            generic.incomplete |= entry.incomplete;
        }
    }
}

fn merge_decl(earlier: &GenericDecl, later: &GenericDecl) -> GenericDecl {
    match (earlier, later) {
        (GenericDecl::Absent, decl) | (decl, GenericDecl::Absent) => decl.clone(),
        (earlier, later) if earlier == later => earlier.clone(),
        _ => GenericDecl::Opaque,
    }
}

impl S4Generic {
    /// The complete formals and the dispatch signature, when established.
    fn established(&self, core_formals: Option<Vec<String>>) -> Option<(Vec<String>, Vec<String>)> {
        let (formals, signature) = match &self.decl {
            GenericDecl::Literal { formals, signature } => (formals.clone(), signature.clone()),
            GenericDecl::Absent => {
                let formals = core_formals?;
                if formals.first().is_some_and(|formal| formal == "...") {
                    return None;
                }
                let signature = formals.iter().filter(|f| *f != "...").cloned().collect();
                (formals, signature)
            }
            GenericDecl::Opaque => return None,
        };
        // A generic whose only formal is `...` dispatches on `...`.
        (!signature.is_empty()).then_some((formals, signature))
    }

    /// Each method as one class per dispatch position, `ANY`-padded, the
    /// last registration of a signature winning. `None` when a registration
    /// does not map onto the signature or mixes named and positional entries.
    fn normalized(&self, signature: &[String]) -> Option<Vec<(Vec<&str>, Option<&str>)>> {
        let mut methods: Vec<(Vec<&str>, Option<&str>)> = Vec::new();
        for method in &self.methods {
            let named = method
                .entries
                .iter()
                .filter(|(name, _)| name.is_some())
                .count();
            if named != 0 && named != method.entries.len() {
                return None;
            }
            let mut classes = vec!["ANY"; signature.len()];
            for (index, (name, class)) in method.entries.iter().enumerate() {
                let position = match name {
                    Some(name) => signature.iter().position(|formal| formal == name)?,
                    None => index,
                };
                *classes.get_mut(position)? = class.as_str();
            }
            methods.retain(|(earlier, _)| *earlier != classes);
            methods.push((classes, method.function.as_deref()));
        }
        Some(methods)
    }
}

impl Definitions {
    pub(crate) fn s4(&self) -> &S4Inventory {
        &self.s4
    }

    pub(crate) fn s4_mut(&mut self) -> &mut S4Inventory {
        &mut self.s4
    }

    /// The project S4 method a call provably dispatches to.
    pub(crate) fn select_s4(&self, call: S4Call<'_>) -> S4Selection<'_> {
        let Some(generic) = self
            .s4
            .generics
            .get(call.head.member())
            .filter(|generic| generic.incomplete || !generic.methods.is_empty())
        else {
            // A computed registration may have made this any generic with a
            // method for any actual's class.
            let classed = call.instances.contains(&true)
                || call
                    .arg_types
                    .iter()
                    .any(|actual| actual.class.has_known_class());
            return if self.s4.computed_name && classed {
                S4Selection::Uncertain
            } else {
                S4Selection::NoCandidate
            };
        };
        // Fall through when no method names any actual's explicit class. An uninterpreted registration may
        // name any of them.
        let named = |class: &str| {
            call.arg_types
                .iter()
                .any(|actual| actual.class.first().is_some_and(|first| *first == *class))
        };
        let classed = call
            .arg_types
            .iter()
            .any(|actual| actual.class.first().is_some());
        if !((generic.incomplete || self.s4.all_incomplete) && classed)
            && !generic
                .methods
                .iter()
                .any(|method| method.entries.iter().any(|(_, class)| named(class)))
        {
            return S4Selection::NoCandidate;
        }
        if let Callee::Qualified { package, .. } = call.head
            && call.own_package != Some(package)
        {
            // A project `setGeneric` makes another package's function a
            // different object; methods on an existing function may reach it.
            return match generic.decl {
                GenericDecl::Literal { .. } => S4Selection::NoCandidate,
                _ => S4Selection::Uncertain,
            };
        }
        if self.s4.all_incomplete || generic.incomplete {
            return S4Selection::Uncertain;
        }
        let Some((formals, signature)) = generic.established(call.core_formals.map(param_names))
        else {
            return S4Selection::Uncertain;
        };
        let (Some(methods), Some(classes)) = (
            generic.normalized(&signature),
            dispatch_classes(&formals, &signature, &call, self.s4.instances_exact()),
        ) else {
            return S4Selection::Uncertain;
        };
        let exact = classes.iter().all(Option::is_some).then(|| {
            methods.iter().find(|(method, _)| {
                method
                    .iter()
                    .zip(&classes)
                    .all(|(entry, class)| class.as_deref() == Some(*entry))
            })
        });
        let receiver_only = || {
            let receiver = classes[0].as_deref()?;
            methods
                .iter()
                .all(|(method, _)| method[1..].iter().all(|entry| *entry == "ANY"))
                .then(|| methods.iter().find(|(method, _)| method[0] == receiver))
                .flatten()
        };
        match exact.flatten().or_else(receiver_only) {
            Some((_, Some(function))) => self
                .live
                .get(*function)
                .map_or(S4Selection::Uncertain, |f| S4Selection::Method(f.as_ref())),
            _ => S4Selection::Uncertain,
        }
    }

    /// Seed each method's dispatch formals with the classes its signature
    /// names, as lower bounds: a formal is a binding, never exact evidence.
    pub(crate) fn seed_s4_parameters<'p>(
        &mut self,
        core_formals: impl Fn(&str) -> Option<&'p [ParamSpec]>,
    ) {
        let mut seeds = Vec::new();
        for (name, generic) in &self.s4.generics {
            let Some((formals, signature)) =
                generic.established(core_formals(name).map(param_names))
            else {
                continue;
            };
            for (classes, function) in generic.normalized(&signature).unwrap_or_default() {
                let Some(function) = function else {
                    continue;
                };
                for (formal, class) in signature.iter().zip(classes) {
                    if class != "ANY" && class != "missing" {
                        let index = formals.iter().position(|f| f == formal);
                        seeds.push((
                            function.to_string(),
                            index,
                            formal.clone(),
                            class.to_string(),
                        ));
                    }
                }
            }
        }
        for (function, index, formal, class) in seeds {
            let Some(parameter) = self
                .live
                .get_mut(&function)
                .and_then(|function| std::sync::Arc::make_mut(function).params.get_mut(index?))
            else {
                continue;
            };
            // The formal receives a supplied actual, never its default. R
            // conforms a method's formals to the generic's; seed a class
            // only where the names agree, and never a literal's implicit one.
            parameter.type_ =
                if parameter.name == formal && !LITERAL_CLASSES.contains(&class.as_str()) {
                    RType::unknown().with_class(ClassVector::guard(&class))
                } else {
                    RType::unknown()
                };
        }
    }
}

fn param_names(params: &[ParamSpec]) -> Vec<String> {
    params.iter().map(|param| param.name.clone()).collect()
}

/// The class each dispatch position receives: `"missing"` for an omitted
/// formal, `None` when not known exactly. `None` overall when the actuals
/// cannot be matched to the generic's formals exactly.
fn dispatch_classes(
    formals: &[String],
    signature: &[String],
    call: &S4Call<'_>,
    instances_exact: bool,
) -> Option<Vec<Option<String>>> {
    let (args, arg_types) = (call.args, call.arg_types);
    if args.iter().any(|argument| {
        matches!(&argument.value, Expr::Missing(_))
            || matches!(&argument.value, Expr::Ident { name, .. } if name == "...")
    }) {
        return None;
    }
    let names: Vec<&str> = formals.iter().map(String::as_str).collect();
    let matched = match_arguments(&names, args);
    if !matched.unmatched_named.is_empty() {
        return None;
    }
    let classes = signature.iter().enumerate().map(|(position, formal)| {
        let index = formals.iter().position(|f| f == formal)?;
        let Some(actual) = matched.arg_for_param(index) else {
            return Some("missing".to_string());
        };
        // Only a `new("A")` call itself proves an exact class. Other
        // constructors and class attributes can name a superclass of the
        // dispatched one (`factor(ordered = TRUE)` is an `ordered`), and a
        // binding may have been replaced or modified since it was read.
        let class = &arg_types.get(actual)?.class;
        if instances_exact && call.instances.get(actual) == Some(&true) && class.has_known_class() {
            return class.first().map(|first| first.to_string());
        }
        // Only a plain literal proves its class is the implicit one: a
        // `dim` attribute alone makes a double dispatch as `matrix`. The
        // receiver keeps explicit classes only.
        let literal = match &args[actual].value {
            Expr::Double(..) => 0,
            Expr::Integer(..) => 1,
            Expr::String(..) => 2,
            Expr::Logical(..) => 3,
            _ => return None,
        };
        (position > 0).then(|| LITERAL_CLASSES[literal].to_string())
    });
    Some(classes.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> FxSet<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn class_shape_collects_slots_attributes_and_bare_head_across_chain() {
        let mut inv = S4Inventory::default();
        inv.note_class_definition(Some("Base"));
        inv.declare_class(
            "Base",
            S4Class {
                slots: vec!["id".into()],
                slot_types: FxMap::default(),
                attributes: vec!["tag".into()],
                contains: vec![],
                bare_head: true,
                ..S4Class::default()
            },
        );
        inv.note_class_definition(Some("Child"));
        inv.declare_class(
            "Child",
            S4Class {
                slots: vec!["x".into()],
                slot_types: FxMap::default(),
                attributes: vec!["extra".into()],
                contains: vec!["Base".into()],
                bare_head: false,
                ..S4Class::default()
            },
        );
        assert_eq!(
            inv.class_shape("Child"),
            Some(S4Shape {
                slots: set(&["id", "x"]),
                attributes: set(&["tag", "extra"]),
                bare_head: true,
            })
        );
    }

    #[test]
    fn class_shape_rejects_external_superclass_duplicate_or_computed_def() {
        let mut inv = S4Inventory::default();
        inv.note_class_definition(Some("ExternalChild"));
        inv.declare_class(
            "ExternalChild",
            S4Class {
                slots: vec!["x".into()],
                contains: vec!["numeric".into()],
                ..S4Class::default()
            },
        );
        assert_eq!(inv.class_shape("ExternalChild"), None);

        inv.note_class_definition(Some("Dup"));
        inv.note_class_definition(Some("Dup"));
        inv.declare_class("Dup", S4Class::default());
        assert_eq!(inv.class_shape("Dup"), None);

        inv.note_class_definition(Some("Ok"));
        inv.declare_class(
            "Ok",
            S4Class {
                slots: vec!["a".into()],
                ..S4Class::default()
            },
        );
        assert!(inv.class_shape("Ok").is_some());
        inv.note_class_definition(None);
        assert_eq!(inv.class_shape("Ok"), None);
    }

    #[test]
    fn class_shape_handles_diamond_and_cycle() {
        let mut inv = S4Inventory::default();
        for (name, slot, contains) in [("A", "a", vec!["B"]), ("B", "b", vec!["A"])] {
            inv.note_class_definition(Some(name));
            inv.declare_class(
                name,
                S4Class {
                    slots: vec![slot.into()],
                    contains: contains.into_iter().map(String::from).collect(),
                    ..S4Class::default()
                },
            );
        }
        assert_eq!(
            inv.class_shape("A"),
            Some(S4Shape {
                slots: set(&["a", "b"]),
                attributes: set(&[]),
                bare_head: false,
            })
        );
    }
}
