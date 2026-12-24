//! Project function definitions: which collected literal a spelling denotes.
//!
//! A definition's identity is its source path and literal span, independent of
//! the names that bind it. Each raw binding spelling names its last definition
//! (later bindings win, as R's top-level rebinding does). A literal that a
//! later binding replaced stays addressable by identity for declaration checks.

use crate::infer::{is_quoted_name, semantic_argument_name, with_quoted};
use crate::{FxMap, FxSet, UserFn};
use ry_core::Span;
use std::sync::Arc;

mod s4;
pub(crate) use s4::{
    ClassDefinitionRef, GenericDecl, S4Call, S4Class, S4ClassChain, S4Inventory, S4Selection,
};

/// Source identity of one function literal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FunctionId {
    path: String,
    start: usize,
    end: usize,
}

impl FunctionId {
    pub(crate) fn new(path: &str, span: Span) -> Self {
        Self {
            path: path.to_string(),
            start: span.start,
            end: span.end,
        }
    }
}

impl UserFn {
    pub(crate) fn id(&self) -> FunctionId {
        FunctionId::new(&self.source_path, self.definition_span)
    }
}

/// A function-position spelling, parsed once. `%op%` is an infix name even
/// when it contains `::`. The member keeps its raw spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Callee<'a> {
    Bare(&'a str),
    /// `pkg::member` and `pkg:::member`.
    Qualified {
        package: &'a str,
        member: &'a str,
    },
}

impl<'a> Callee<'a> {
    pub(crate) fn parse(spelling: &'a str) -> Self {
        if spelling.starts_with('%') && spelling.ends_with('%') {
            return Self::Bare(spelling);
        }
        match crate::resolve::split_qualified(spelling) {
            Some((package, member)) => Self::Qualified { package, member },
            None => Self::Bare(spelling),
        }
    }

    pub(crate) fn member(self) -> &'a str {
        match self {
            Self::Bare(member) | Self::Qualified { member, .. } => member,
        }
    }

    pub(crate) fn is_qualified(self) -> bool {
        matches!(self, Self::Qualified { .. })
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Definitions {
    /// The last definition bound to each raw spelling.
    live: FxMap<String, Arc<UserFn>>,
    /// The raw spelling whose live entry is each definition.
    live_ids: FxMap<FunctionId, String>,
    /// Literals a later same-spelling binding replaced.
    replaced: FxMap<FunctionId, Arc<UserFn>>,
    /// Names whose live entry need not be the function a call reaches:
    /// literals with disagreeing formals (which one wins depends on
    /// evaluation and collation order), and names a global non-literal or
    /// outward write may rebind.
    unstable: FxSet<String>,
    /// `(semantic_name, param_index)` pairs where redefined literals disagree
    /// on `required_without_return` (#1007).
    disagreeing_without_return: FxSet<(String, usize)>,
    /// Names more than one literal binds.
    redefined: FxSet<String>,
    /// Every raw spelling's prefixes that end before a `.` (`print` for
    /// `print.foo`), so an S3 method lookup does not scan `live` (#697).
    method_prefixes: FxSet<String>,
    /// Semantic names that have at least one quoted raw spelling (`` `f` ``,
    /// `'f'`, `"f"`) in `live`, so lookups for ordinary unquoted names never
    /// probe or allocate quoted spellings.
    quoted_semantic_names: FxSet<String>,
    /// S4 generic and method registrations; methods name their literals
    /// by raw binding spelling in `live`.
    s4: S4Inventory,
}

impl Definitions {
    /// The definition a call head or callback with this spelling selects. A
    /// qualified spelling selects only a definition from that package's R
    /// sources. Unknown provenance cannot establish namespace membership. An
    /// exact raw binding wins, else any quoted binding of the same name.
    pub(crate) fn select(&self, callee: Callee<'_>) -> Option<&UserFn> {
        self.select_in(callee, None)
    }

    /// [`Self::select`] for a call made from `namespace`'s `R/` code. R
    /// builds a namespace from `R/` only, so a bare spelling there selects
    /// only that package's definitions, never a test's or script's.
    pub(crate) fn select_in(&self, callee: Callee<'_>, namespace: Option<&str>) -> Option<&UserFn> {
        self.select_in_entry(callee, namespace).map(Arc::as_ref)
    }

    /// Cheap O(1) `Arc`-cloned [`Self::select_in`] for call-head retention.
    pub(crate) fn select_in_arc(
        &self,
        callee: Callee<'_>,
        namespace: Option<&str>,
    ) -> Option<Arc<UserFn>> {
        self.select_in_entry(callee, namespace).map(Arc::clone)
    }

    fn select_in_entry(&self, callee: Callee<'_>, namespace: Option<&str>) -> Option<&Arc<UserFn>> {
        let member = callee.member();
        self.live
            .get(member)
            .or_else(|| {
                if !self.quoted_semantic_names.contains(member) {
                    return None;
                }
                // Only a quoted spelling can still match. Probe those
                // directly; scanning `live` made every unresolved call
                // proportional to the number of definitions (#697). When
                // several match, keep the scan's choice.
                let mut first = None;
                let mut matches = 0usize;
                for quote in *b"`'\"" {
                    if let Some(found) = with_quoted(quote, member, |q| self.live.get(q)) {
                        if first.is_none() {
                            first = Some(found);
                        }
                        matches += 1;
                    }
                }
                if matches == 0 {
                    return None;
                }
                if matches == 1 {
                    return first;
                }
                self.live
                    .iter()
                    .find(|(name, _)| semantic_argument_name(name) == member)
                    .map(|(_, function)| function)
            })
            .filter(|function| {
                let package = match callee {
                    Callee::Bare(_) => namespace,
                    Callee::Qualified { package, .. } => Some(package),
                };
                package.is_none_or(|package| function.source_package.as_deref() == Some(package))
            })
    }

    /// Whether `live` has any quoted spelling whose semantic name is `semantic`.
    #[inline]
    pub(crate) fn has_quoted_spelling(&self, semantic: &str) -> bool {
        self.quoted_semantic_names.contains(semantic)
    }

    /// Conservative guard: whether a project binding has this exact raw
    /// spelling. A quoted binding does not satisfy its bare spelling.
    pub(crate) fn binds(&self, raw: &str) -> bool {
        self.live.contains_key(raw)
    }

    /// Borrow the live project function for an exact raw spelling.
    pub(crate) fn live_by_raw(&self, raw: &str) -> Option<&UserFn> {
        self.live.get(raw).map(Arc::as_ref)
    }

    /// Whether some raw spelling starts with `generic` followed by `.`.
    pub(crate) fn has_method_prefix(&self, generic: &str) -> bool {
        self.method_prefixes.contains(generic)
    }

    /// Any recorded direct literal, live or replaced, by source identity.
    pub(crate) fn get(&self, id: &FunctionId) -> Option<&UserFn> {
        self.get_entry(id).map(Arc::as_ref)
    }

    /// Cheap O(1) `Arc`-cloned [`Self::get`].
    pub(crate) fn get_arc(&self, id: &FunctionId) -> Option<Arc<UserFn>> {
        self.get_entry(id).map(Arc::clone)
    }

    fn get_entry(&self, id: &FunctionId) -> Option<&Arc<UserFn>> {
        match self.live_ids.get(id) {
            Some(name) => self.live.get(name),
            None => self.replaced.get(id),
        }
    }

    /// Whether the literal is still the last definition of some spelling.
    pub(crate) fn is_live(&self, id: &FunctionId) -> bool {
        self.live_ids.contains_key(id)
    }

    /// Whether every binding of `name` is a literal with the same formals.
    pub(crate) fn has_single_contract(&self, name: &str) -> bool {
        !self.unstable.contains(semantic_argument_name(name))
    }

    /// Whether every binding of `name` agrees on `required_without_return` for
    /// formal `index` (#1007).
    pub(crate) fn param_agrees_without_return(&self, name: &str, index: usize) -> bool {
        let semantic = semantic_argument_name(name);
        !self.unstable.contains(semantic)
            && !self
                .disagreeing_without_return
                .contains(&(semantic.to_string(), index))
    }

    /// Whether `name` has a single contract and only one literal binds it.
    pub(crate) fn has_single_definition(&self, name: &str) -> bool {
        self.has_single_contract(name) && !self.redefined.contains(semantic_argument_name(name))
    }

    /// Note that a non-literal or outward write may rebind `name`.
    pub(crate) fn mark_unstable(&mut self, name: String) {
        self.unstable.insert(name);
    }

    // Name-keyed storage for the fixpoint and incremental `Project`, whose
    // refinement scope is keyed by raw binding spelling.

    /// The live definition of every raw binding spelling.
    pub(crate) fn live(&self) -> impl Iterator<Item = (&String, &UserFn)> {
        self.live.iter().map(|(k, v)| (k, v.as_ref()))
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &String> {
        self.live.keys()
    }

    pub(crate) fn live_named(&self, raw: &str) -> Option<&UserFn> {
        self.live.get(raw).map(Arc::as_ref)
    }

    pub(crate) fn live_mut(&mut self, raw: &str) -> Option<&mut UserFn> {
        self.live.get_mut(raw).map(Arc::make_mut)
    }

    pub(crate) fn len(&self) -> usize {
        self.live.len()
    }

    /// Bind `raw` to `function`, keeping a replaced literal addressable.
    /// Returns the replaced entry's return slot.
    pub(crate) fn bind(&mut self, raw: String, function: UserFn) -> Option<usize> {
        let id = function.id();
        let previous = self.bind_live(raw.clone(), Arc::new(function));
        self.live_ids.insert(id, raw);
        previous
    }

    /// Bind without recording which spelling names the new literal.
    fn bind_live(&mut self, raw: String, function: Arc<UserFn>) -> Option<usize> {
        let id = function.id();
        // Quoted spellings (`` `f` ``, `"f"`) bind the same R name as `f`.
        let semantic_str = semantic_argument_name(&raw);
        let mut others: Vec<&UserFn> = Vec::new();
        if let Some(other) = self.live.get(semantic_str)
            && other.id() != id
        {
            others.push(other.as_ref());
        }
        if self.quoted_semantic_names.contains(semantic_str) {
            for quote in *b"`'\"" {
                if let Some(other) = with_quoted(quote, semantic_str, |q| self.live.get(q))
                    && other.id() != id
                {
                    others.push(other.as_ref());
                }
            }
        }
        let mut semantic_owned: Option<String> = None;
        let mut get_semantic = || {
            semantic_owned
                .get_or_insert_with(|| semantic_str.to_string())
                .clone()
        };
        if others.iter().any(|other| !other.formals_agree(&function)) {
            self.unstable.insert(get_semantic());
        }
        for other in &others {
            if other.params.len() == function.params.len() {
                for (index, (left, right)) in other.params.iter().zip(&function.params).enumerate()
                {
                    if left.required_without_return != right.required_without_return {
                        self.disagreeing_without_return
                            .insert((get_semantic(), index));
                    }
                }
            }
        }
        if !others.is_empty() {
            self.redefined.insert(get_semantic());
        }
        if is_quoted_name(&raw) {
            self.quoted_semantic_names.insert(get_semantic());
        }
        for (dot, _) in raw.match_indices('.') {
            self.method_prefixes.insert(raw[..dot].to_string());
        }
        let previous = self.live.insert(raw.clone(), function)?;
        let previous_id = previous.id();
        // Another spelling may still bind the same literal (`f <- g <- function() ...`).
        if previous_id != id && self.live_ids.get(&previous_id) == Some(&raw) {
            self.live_ids.remove(&previous_id);
            let slot = previous.return_slot;
            self.replaced.insert(previous_id, previous);
            return Some(slot);
        }
        Some(previous.return_slot)
    }

    /// Remove `raw` from the live map, keeping the definition addressable by
    /// its [`FunctionId`] in `replaced`.
    pub(crate) fn remove_live(&mut self, raw: &str) -> Option<UserFn> {
        let removed = self.live.remove(raw)?;
        let id = removed.id();
        if self.live_ids.get(&id).is_some_and(|name| name == raw) {
            self.live_ids.remove(&id);
            self.replaced.insert(id, Arc::clone(&removed));
        }
        if is_quoted_name(raw) {
            let semantic = semantic_argument_name(raw);
            let still_quoted = (*b"`'\"")
                .into_iter()
                .any(|quote| with_quoted(quote, semantic, |q| self.live.contains_key(q)));
            if !still_quoted {
                self.quoted_semantic_names.remove(semantic);
            }
        }
        Some(Arc::unwrap_or_clone(removed))
    }

    /// Merge a later file's definitions. Its bindings replace same-spelled
    /// earlier ones. `slot_offset` shifts its return slots into this table's.
    pub(crate) fn append(&mut self, later: &Definitions, slot_offset: usize) {
        let shifted = |function: &Arc<UserFn>| {
            if slot_offset == 0 {
                Arc::clone(function)
            } else {
                let mut copy = (**function).clone();
                copy.return_slot += slot_offset;
                Arc::new(copy)
            }
        };
        for (name, function) in &later.live {
            self.bind_live(name.clone(), shifted(function));
        }
        // The later table already decided which spelling names a literal
        // bound twice (`f <- g <- function() ...`); keep its decision rather
        // than the merge's iteration order.
        self.live_ids.extend(
            later
                .live_ids
                .iter()
                .map(|(id, name)| (id.clone(), name.clone())),
        );
        self.replaced.extend(
            later
                .replaced
                .iter()
                .map(|(id, function)| (id.clone(), shifted(function))),
        );
        self.unstable.extend(later.unstable.iter().cloned());
        self.disagreeing_without_return
            .extend(later.disagreeing_without_return.iter().cloned());
        self.redefined.extend(later.redefined.iter().cloned());
        self.s4.append(&later.s4);
    }
}

/// The live definition of a raw binding spelling; panics when unbound.
impl<S: AsRef<str> + ?Sized> std::ops::Index<&S> for Definitions {
    type Output = UserFn;

    fn index(&self, raw: &S) -> &UserFn {
        self.live[raw.as_ref()].as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UserParam;
    use ry_core::types::RType;
    use std::sync::{Arc, OnceLock};

    fn literal(path: &str, start: usize, formals: &[&str], package: Option<&str>) -> UserFn {
        UserFn {
            params: formals
                .iter()
                .map(|name| UserParam {
                    name: name.to_string(),
                    type_: RType::unknown(),
                    required: true,
                    required_without_return: true,
                    defaulted: false,
                    defused: false,
                    forcing_defaults: Vec::new(),
                    quoting: false,
                    unforced: false,
                    missing_only: false,
                    injection: None,
                })
                .collect(),
            source_params: Arc::from(Vec::new()),
            source_path: path.to_string(),
            source_package: package.map(str::to_string),
            definition_span: Span {
                start,
                end: start + 10,
                ..Span::default()
            },
            source_native_path: None,
            body: Arc::from(Vec::new()),
            outward_writes: Arc::new(OnceLock::new()),
            bound_names: Arc::new(OnceLock::new()),
            contract: None,
            local_return_masked: false,
            return_slot: start,
        }
    }

    #[test]
    fn callee_parse_splits_qualifiers_but_not_infix_names() {
        assert_eq!(Callee::parse("f"), Callee::Bare("f"));
        assert_eq!(Callee::parse("%::%"), Callee::Bare("%::%"));
        assert_eq!(
            Callee::parse("pkg::f"),
            Callee::Qualified {
                package: "pkg",
                member: "f"
            }
        );
        assert_eq!(
            Callee::parse("pkg:::f"),
            Callee::Qualified {
                package: "pkg",
                member: "f"
            }
        );
    }

    #[test]
    fn select_requires_the_qualifying_package_to_own_the_definition() {
        let mut definitions = Definitions::default();
        definitions.bind("f".into(), literal("R/a.R", 1, &["x"], Some("mypkg")));
        definitions.bind("g".into(), literal("a.R", 20, &["x"], None));
        let selected = |spelling| definitions.select(Callee::parse(spelling)).is_some();
        assert!(selected("f") && selected("mypkg::f") && selected("mypkg:::f"));
        assert!(!selected("other::f"));
        // Unknown provenance cannot establish namespace membership.
        assert!(selected("g") && !selected("pkg::g"));
    }

    #[test]
    fn exact_raw_binding_wins_over_a_later_quoted_one() {
        let mut definitions = Definitions::default();
        definitions.bind("f".into(), literal("a.R", 1, &["x"], None));
        definitions.bind("`f`".into(), literal("a.R", 20, &["y"], None));
        definitions.bind("`%+%`".into(), literal("a.R", 40, &["e1", "e2"], None));
        let select = |spelling| {
            definitions
                .select(Callee::Bare(spelling))
                .unwrap()
                .return_slot
        };
        assert_eq!(select("f"), 1);
        assert_eq!(select("%+%"), 40);
        assert!(definitions.binds("f") && !definitions.binds("%+%"));
        assert!(!definitions.has_single_contract("f"));
    }

    #[test]
    fn a_second_literal_for_a_name_ends_its_single_definition() {
        let mut definitions = Definitions::default();
        let shared = literal("a.R", 1, &["x"], None);
        definitions.bind("f".into(), shared.clone());
        definitions.bind("g".into(), shared);
        assert!(definitions.has_single_definition("f"));
        let mut later = Definitions::default();
        later.bind("`f`".into(), literal("b.R", 1, &["x"], None));
        definitions.append(&later, 0);
        assert!(!definitions.has_single_definition("f"));
        assert!(definitions.has_single_contract("f"));
        assert!(definitions.has_single_definition("g"));
    }

    #[test]
    fn replaced_literal_stays_addressable_by_identity() {
        let mut definitions = Definitions::default();
        let first = literal("a.R", 1, &["x"], None);
        let shared = literal("a.R", 20, &["x"], None);
        assert_eq!(definitions.bind("f".into(), first.clone()), None);
        assert_eq!(definitions.bind("f".into(), shared.clone()), Some(1));
        // `f <- g <- function(x) ...`: rebinding `f` leaves the literal live as `g`.
        definitions.bind("g".into(), shared.clone());
        definitions.bind("f".into(), literal("a.R", 40, &["x"], None));
        assert!(!definitions.is_live(&first.id()));
        assert_eq!(definitions.get(&first.id()).unwrap().return_slot, 1);
        assert!(definitions.is_live(&shared.id()));
        assert_eq!(definitions["f"].return_slot, 40);
        assert!(definitions.has_single_contract("f"));
    }

    #[test]
    fn append_keeps_the_later_tables_identity_winners() {
        let mut earlier = Definitions::default();
        earlier.bind("f".into(), literal("a.R", 1, &["x"], None));
        let mut later = Definitions::default();
        // One literal bound twice; `g` is the spelling the later file bound last.
        let mut as_f = literal("b.R", 1, &["y"], None);
        as_f.return_slot = 0;
        let mut as_g = as_f.clone();
        as_g.return_slot = 1;
        let id = as_f.id();
        later.bind("f".into(), as_f);
        later.bind("g".into(), as_g);
        earlier.append(&later, 100);
        assert_eq!(earlier.get(&id).unwrap().return_slot, 101);
        assert_eq!(earlier["f"].return_slot, 100);
        let replaced = literal("a.R", 1, &["x"], None).id();
        assert!(!earlier.is_live(&replaced) && earlier.get(&replaced).is_some());
        // The two files disagree on `f`'s formals.
        assert!(!earlier.has_single_contract("f"));
    }
}
