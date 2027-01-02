//! Per-use facts for editor hover: the type an identifier has where it is
//! read, and what a call head resolves to. Captured only on request, during
//! the diagnostic walk, so batch checks pay nothing.

use crate::resolve::{BASE_DATABASE_PACKAGES, MethodSite, split_qualified};
use crate::{Checker, OpacityReason, Scope};
use ry_core::Span;
use ry_core::types::{ClassVector, RType};
use std::borrow::Cow;
use std::collections::HashMap;

/// Where a hover fact's type came from: a declaration (an adopted typehint
/// contract or a base/package stub), `ry`'s own inference, or a join of paths
/// with different origins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TypeOrigin {
    /// Observed by `ry` from literals, expressions, or project function bodies.
    #[default]
    Inferred,
    /// Promised by an adopted source declaration (such as a `typehint` contract).
    Contract,
    /// Promised by a base or package stub (typeshed).
    Stub,
    /// Joined across paths or visits with different origins (e.g. a declared
    /// parameter reassigned on one branch).
    Mixed,
}

impl TypeOrigin {
    /// Join two origins along a control-flow merge or across multiple visits.
    pub fn join(self, other: Self) -> Self {
        if self == other { self } else { Self::Mixed }
    }
}

/// What the checker knew at an identifier read.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadFact {
    /// The type the identifier had there, joined over every visit of the site.
    pub ty: RType,
    /// Where `ty` came from.
    pub origin: TypeOrigin,
}

/// What the checker knew at each use site of one file, sorted by span.
#[derive(Clone, Debug, Default)]
pub struct UseFacts {
    /// Identifier reads and the type each had there, joined over every
    /// visit of the site.
    pub reads: Vec<(Span, ReadFact)>,
    /// Call heads and what each resolved to.
    pub calls: Vec<(Span, CallFact)>,
}

impl UseFacts {
    /// The innermost fact whose span contains byte `offset`. A call head
    /// wins over a read at the same site.
    pub fn at(&self, offset: usize) -> Option<UseFact<'_>> {
        let contains = |span: &Span| span.start <= offset && offset < span.end;
        let width = |span: &Span| span.end - span.start;
        let call = self
            .calls
            .iter()
            .filter(|(span, _)| contains(span))
            .min_by_key(|(span, _)| width(span));
        let read = self
            .reads
            .iter()
            .filter(|(span, _)| contains(span))
            .min_by_key(|(span, _)| width(span));
        match (call, read) {
            (Some((call_span, call)), Some((read_span, _)))
                if width(call_span) <= width(read_span) =>
            {
                Some(UseFact::Call(*call_span, call))
            }
            (_, Some((span, ty))) => Some(UseFact::Read(*span, ty)),
            (Some((span, call)), None) => Some(UseFact::Call(*span, call)),
            (None, None) => None,
        }
    }
}

/// One fact from [`UseFacts::at`].
#[derive(Clone, Copy, Debug)]
pub enum UseFact<'a> {
    Read(Span, &'a ReadFact),
    Call(Span, &'a CallFact),
}

/// What a call head resolved to.
#[derive(Clone, Debug, PartialEq)]
pub struct CallFact {
    /// The head as written, `f` or `pkg::f`.
    pub name: String,
    pub callee: CalleeOrigin,
    /// The callee's formal names; `None` when ry cannot recover them.
    pub params: Option<Vec<String>>,
    /// The call's result type, joined over every visit of the site.
    pub result: RType,
    /// Where `result` came from.
    pub result_origin: TypeOrigin,
    /// Adopted declaration contract attached to the callee, when any.
    pub declared_contract: Option<ry_core::declarations::DeclaredSignature>,
    /// Why `result` is opaque, when ry can attribute it (#809).
    pub opacity: Option<OpacityReason>,
    /// The project S3 method the call dispatches to, or the candidates
    /// when the receiver's class is unknown.
    pub dispatch: Option<S3Dispatch>,
}

/// What S3 dispatch selected among the project's methods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum S3Dispatch {
    /// The method dispatch selects.
    Method(S3Method),
    /// The receiver's class is unknown; these are the project's methods
    /// for the generic.
    Candidates(Vec<S3Method>),
}

/// A project S3 method, `generic.class`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3Method {
    pub name: String,
    /// Where the method is defined, when it is a function literal.
    pub definition: Option<(String, Span)>,
}

/// Where a call head's definition comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CalleeOrigin {
    /// A function defined in this project's source: a project function, or
    /// a binding to a function literal visible at the call.
    Project { path: String, definition: Span },
    /// A package function known from its stub. `package` is `None` for an
    /// unqualified name answered by the shared base database, and
    /// `version`, the stub's version, is empty for that database.
    Package {
        package: Option<String>,
        version: String,
    },
    /// A local binding the checker treats as an opaque callable.
    Local,
    /// Nothing the checker can name.
    Unknown,
}

/// The capture state while a walk records use facts.
#[derive(Default)]
pub(crate) struct UseCapture {
    reads: HashMap<Span, ReadFact>,
    /// Each head with what the visits so far observed: none until a walk
    /// finishes the call.
    calls: HashMap<Span, (CallFact, Option<Observed>)>,
    /// S3 dispatch noted while a call is inferred, keyed by the call's
    /// span and consumed when its result is recorded.
    dispatch: HashMap<Span, S3Dispatch>,
    /// Result provenance noted while a call is inferred, keyed by the call's
    /// span and consumed when its result is recorded.
    result_origin: HashMap<Span, TypeOrigin>,
    /// Adopted declaration contract noted while a call is checked, keyed by
    /// the call's span and consumed when its result is recorded.
    declared_contract: HashMap<Span, ((String, Span), ry_core::declarations::DeclaredSignature)>,
}

/// The joined result of every finished visit of one call, and the opacity
/// reason, dispatch, and adopted contract they all agree on.
struct Observed {
    result: RType,
    result_origin: TypeOrigin,
    declared_contract: Option<((String, Span), ry_core::declarations::DeclaredSignature)>,
    opacity: Option<OpacityReason>,
    dispatch: Option<S3Dispatch>,
}

impl UseCapture {
    pub(crate) fn clear(&mut self) {
        self.reads.clear();
        self.calls.clear();
        self.dispatch.clear();
        self.result_origin.clear();
        self.declared_contract.clear();
    }

    pub(crate) fn take(&mut self) -> UseFacts {
        let mut reads: Vec<_> = self.reads.drain().collect();
        reads.sort_by_key(|(span, _)| (span.start, span.end));
        self.dispatch.clear();
        self.result_origin.clear();
        self.declared_contract.clear();
        let mut calls: Vec<_> = self
            .calls
            .drain()
            .map(|(span, (mut call, observed))| {
                if let Some(observed) = observed {
                    call.result = observed.result;
                    call.result_origin = observed.result_origin;
                    call.declared_contract = observed.declared_contract.map(|(_, sig)| sig);
                    call.opacity = observed.opacity.filter(|_| call.result.mode.is_unknown());
                    call.dispatch = observed.dispatch;
                }
                (span, call)
            })
            .collect();
        calls.sort_by_key(|(span, _)| (span.start, span.end));
        UseFacts { reads, calls }
    }
}

/// Whether `source[span]` spells `name`, ignoring spacing and surrounding
/// quotes: `` `f` ``, `"f"`, and `pkg :: f` spell their bare forms.
pub(crate) fn source_written_as(source: &str, span: Span, name: &str) -> bool {
    if span.start >= span.end {
        return false;
    }
    fn spelling(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '`' | '"' | '\''))
    }
    source
        .get(span.start..span.end)
        .is_some_and(|written| spelling(written).eq(spelling(name)))
}

impl Checker {
    /// Whether `span` spells `name` in the source, so the site is one the
    /// user wrote rather than one a rewrite synthesized. Spacing and name
    /// quotes do not count: `` `f` ``, `"f"` and `pkg :: f` spell their
    /// bare forms.
    pub(crate) fn written_as(&self, span: Span, name: &str) -> bool {
        source_written_as(&self.source, span, name)
    }

    /// Record the type an identifier read had and where it came from.
    pub(crate) fn record_read(&mut self, name: &str, span: Span, ty: &RType, origin: TypeOrigin) {
        // Cheap when capture is off: batch checks take this path.
        if self.use_capture.is_none() || self.discarding || !self.written_as(span, name) {
            return;
        }
        if let Some(capture) = &mut self.use_capture {
            capture
                .reads
                .entry(span)
                .and_modify(|previous| {
                    previous.ty =
                        std::mem::replace(&mut previous.ty, RType::unknown()).join(ty.clone());
                    previous.origin = previous.origin.join(origin);
                })
                .or_insert_with(|| ReadFact {
                    ty: ty.clone(),
                    origin,
                });
        }
    }

    /// Record a statement-position `return()` or `invisible()` head, which
    /// the walk gives base semantics by name. A head a local or project
    /// binding masks is skipped, since the result recorded there is not
    /// what that function returns.
    pub(crate) fn record_statement_exit_head(&mut self, name: &str, span: Span, scope: &Scope) {
        if self.use_capture.is_none() || self.discarding {
            return;
        }
        let semantic_name = scope.function_alias(name).unwrap_or(name).to_owned();
        let lookup_name = crate::semantic_lists::bare_name(&semantic_name);
        if !self
            .call_head_binding(&semantic_name, lookup_name, scope)
            .is_local()
        {
            self.record_call_head(name, &semantic_name, lookup_name, span, scope);
        }
    }

    /// Record what the call head `name` at `span` resolves to in `scope`.
    pub(crate) fn record_call_head(
        &mut self,
        name: &str,
        semantic_name: &str,
        lookup_name: &str,
        span: Span,
        scope: &Scope,
    ) {
        let recorded = |capture: &UseCapture| capture.calls.contains_key(&span);
        if self.use_capture.as_ref().is_none_or(recorded)
            || self.discarding
            || !self.written_as(span, name)
        {
            return;
        }
        let (callee, params) = self.describe_callee(semantic_name, lookup_name, scope);
        if let Some(capture) = &mut self.use_capture {
            let call = CallFact {
                name: name.to_owned(),
                callee,
                params,
                result: RType::unknown(),
                result_origin: TypeOrigin::Inferred,
                declared_contract: None,
                opacity: None,
                dispatch: None,
            };
            capture.calls.insert(span, (call, None));
        }
    }

    /// Note the adopted declaration contract proven to govern the call at `call_span`.
    pub(crate) fn record_call_contract(
        &mut self,
        call_span: Span,
        target: (String, Span),
        signature: ry_core::declarations::DeclaredSignature,
    ) {
        if self.discarding {
            return;
        }
        if let Some(capture) = &mut self.use_capture {
            capture
                .declared_contract
                .insert(call_span, (target, signature));
        }
    }

    /// Note where the result of the call at `call_span` came from.
    pub(crate) fn record_call_origin(&mut self, call_span: Span, origin: TypeOrigin) {
        if self.discarding {
            return;
        }
        if let Some(capture) = &mut self.use_capture {
            capture.result_origin.insert(call_span, origin);
        }
    }

    /// Join `result` into the call fact recorded for the head at `span`,
    /// with the reason it is opaque when the walk attributed one and the
    /// S3 dispatch noted for the call at `call_span`.
    pub(crate) fn record_call_result(
        &mut self,
        span: Span,
        call_span: Span,
        result: &RType,
        opacity: Option<OpacityReason>,
    ) {
        if self.discarding {
            return;
        }
        let Some(capture) = &mut self.use_capture else {
            return;
        };
        let dispatch = capture.dispatch.remove(&call_span);
        let result_origin = capture
            .result_origin
            .remove(&call_span)
            .unwrap_or(TypeOrigin::Inferred);
        let declared_contract = capture.declared_contract.remove(&call_span);
        if let Some((_, observed)) = capture.calls.get_mut(&span) {
            // A reason, dispatch, or contract stands only if every visit agrees on it:
            // a visit that resolved the call differently leaves the join unexplained.
            *observed = Some(match observed.take() {
                Some(previous) => Observed {
                    result: previous.result.join(result.clone()),
                    result_origin: previous.result_origin.join(result_origin),
                    declared_contract: previous.declared_contract.filter(|(target, _)| {
                        declared_contract
                            .as_ref()
                            .is_some_and(|(next_target, _)| next_target == target)
                    }),
                    opacity: previous.opacity.filter(|reason| opacity == Some(*reason)),
                    dispatch: previous
                        .dispatch
                        .filter(|seen| dispatch.as_ref() == Some(seen)),
                },
                None => Observed {
                    result: result.clone(),
                    result_origin,
                    declared_contract,
                    opacity,
                    dispatch,
                },
            });
        }
    }

    /// S3 dispatch of the call at `span` selected the project `method`.
    /// A guarded receiver (`inherits(x, "foo")` evidence) may carry an
    /// earlier class that selects another method, so it gets no claim.
    pub(crate) fn record_s3_method(
        &mut self,
        span: Span,
        method: S3Method,
        class: ry_core::types::ClassRef<'_>,
    ) {
        // A project that registers methods at run time (`registerS3method()`
        // or `.S3method()` in `.onLoad`) may answer an earlier class than
        // `method`: ry keeps the registered name, not its `(generic, class)`.
        if self.discarding || class.guarded() || self.fn_table.r6.runtime_dispatch {
            return;
        }
        if let Some(capture) = &mut self.use_capture {
            capture.dispatch.insert(span, S3Dispatch::Method(method));
        }
    }

    /// S3 dispatch of the call at `span` selected the project method for
    /// `(generic, class)` whose return is `slot`. A `default` method only
    /// stands when the class vector is complete: a class past the stored
    /// ones may select another method.
    pub(crate) fn record_s3_slot(
        &mut self,
        span: Span,
        generic: &str,
        class: &str,
        slot: usize,
        classes: ry_core::types::ClassRef<'_>,
    ) {
        if !self.capturing_uses()
            || classes.guarded()
            || (class == "default" && usize::from(classes.len()) >= ClassVector::CAPACITY)
        {
            return;
        }
        let method = self.s3_method(format!("{generic}.{class}").into(), MethodSite::Slot(slot));
        self.record_s3_method(span, method, classes);
    }

    /// The receiver of the call at `span` has an unknown class. Note the
    /// methods the project defines for `generics`, from the rungs
    /// `s3_lookup_method` reads: the method table, and `generic.class`
    /// literals of a `UseMethod` generic. This is an inventory, not a
    /// dispatch claim: a registration may outrank a listed method.
    pub(crate) fn record_s3_candidates(&mut self, span: Span, generics: &[&str]) {
        if !self.capturing_uses() {
            return;
        }
        let mut methods: Vec<S3Method> = self
            .fn_table
            .s3_methods
            .iter()
            .filter(|((generic, _), _)| generics.contains(&generic.as_str()))
            .map(|((generic, class), slot)| {
                self.s3_method(format!("{generic}.{class}").into(), MethodSite::Slot(*slot))
            })
            .collect();
        for generic in generics
            .iter()
            .filter(|generic| self.is_user_generic(generic))
        {
            let prefix = format!("{generic}.");
            for name in self.fn_table.functions.names() {
                if name.len() > prefix.len() && name.starts_with(&prefix) {
                    let function = self.fn_table.functions.live_named(name);
                    methods.push(S3Method {
                        name: name.clone(),
                        definition: function.map(definition_of),
                    });
                }
            }
        }
        methods.sort_by(|a, b| a.name.cmp(&b.name));
        methods.dedup_by(|a, b| a.name == b.name);
        if methods.is_empty() {
            return;
        }
        if let Some(capture) = &mut self.use_capture {
            capture
                .dispatch
                .insert(span, S3Dispatch::Candidates(methods));
        }
    }

    /// Whether no receiver class before `class_index` has an S3 method for
    /// `generic` on any rung of the dispatch ladder.
    pub(crate) fn earlier_classes_miss(
        &self,
        generic: &str,
        receiver: &RType,
        class_index: usize,
    ) -> bool {
        receiver
            .class()
            .names_slice()
            .iter()
            .take(class_index)
            .flatten()
            .all(|class| {
                // Each earlier class tries every rung: `Math.a` answers
                // `abs` on `c("a", "b")` before `abs.b`.
                crate::higher_order::s3_dispatch_generics(generic)
                    .iter()
                    .all(|rung| self.s3_lookup_method(rung, class).is_none())
            })
    }

    /// Whether this walk records use facts.
    pub(crate) fn capturing_uses(&self) -> bool {
        self.use_capture.is_some() && !self.discarding
    }

    /// The hover view of a selected method, with its definition site.
    pub(crate) fn s3_method(&self, name: Cow<'_, str>, site: MethodSite<'_>) -> S3Method {
        let function = match site {
            MethodSite::Literal(function) => Some(function),
            MethodSite::Slot(slot) => self.function_with_return_slot(slot),
        };
        S3Method {
            name: name.into_owned(),
            definition: function.map(definition_of),
        }
    }

    /// Describe the callee the way `resolve_call_head` selects it: a
    /// project function first, then a local that may be a function, then a
    /// package stub.
    fn describe_callee(
        &self,
        semantic_name: &str,
        lookup_name: &str,
        scope: &Scope,
    ) -> (CalleeOrigin, Option<Vec<String>>) {
        let formals = |function: &crate::fn_table::UserFn| -> Vec<String> {
            function
                .params
                .iter()
                .map(|param| param.name.clone())
                .collect()
        };
        if let Some(function) = self.call_head_project_function(semantic_name, lookup_name, scope) {
            let callee = CalleeOrigin::Project {
                path: function.source_path.clone(),
                definition: function.definition_span,
            };
            return (callee, Some(formals(function)));
        }
        let qualified = crate::definitions::Callee::parse(semantic_name).is_qualified();
        if !qualified
            && (scope.is_lexical_function(lookup_name) || scope.binding_may_be_callee(lookup_name))
        {
            // A binding to a function literal in this file is that literal,
            // found by its identity since a nested name is stored mangled.
            let Some(definition) = scope.lexical_definition(lookup_name) else {
                return (CalleeOrigin::Local, None);
            };
            let params = self
                .fn_table
                .functions
                .get(&crate::definitions::FunctionId::new(&self.path, definition))
                .map(formals);
            let callee = CalleeOrigin::Project {
                path: self.path.clone(),
                definition,
            };
            return (callee, params);
        }
        let Some(signature) = self.resolve_typeshed_sig_ref(semantic_name) else {
            return (CalleeOrigin::Unknown, None);
        };
        let params = signature
            .params
            .iter()
            .map(|param| param.name.clone())
            .collect();
        (self.stub_package(semantic_name, signature), Some(params))
    }

    /// The package whose stub supplied `signature` for `name`.
    fn stub_package(&self, name: &str, signature: &ry_typeshed::FunctionSig) -> CalleeOrigin {
        let bare = crate::semantic_lists::bare_name(name);
        let supplies = |package: &str| -> bool {
            if let Some(user_stub) = self.user_stubs.get(package) {
                user_stub
                    .functions
                    .values()
                    .any(|candidate| std::ptr::eq(candidate, signature))
            } else {
                ry_typeshed::embedded_package_function(package, bare)
                    .is_some_and(|candidate| std::ptr::eq(candidate, signature))
            }
        };
        let qualifier = split_qualified(name).map(|(package, _)| package);
        let imported = self.imported_from.get(name).map(String::as_str);
        let package = qualifier
            .into_iter()
            .chain(imported)
            .chain(self.search_path(&self.bare_loaded))
            .find(|&package| supplies(package));
        if let Some(package) = package {
            let version = self
                .user_stubs
                .get(package)
                .map(|typeshed| typeshed.version.clone())
                .or_else(|| ry_typeshed::embedded_package_version(package).map(str::to_owned))
                .unwrap_or_default();
            return CalleeOrigin::Package {
                package: Some(package.to_owned()),
                version,
            };
        }
        // The shared base database answers standard-package names.
        let package = qualifier
            .or(imported)
            .filter(|package| BASE_DATABASE_PACKAGES.contains(package))
            .map(str::to_owned);
        // The database version is ry's, not R's, so it is not shown.
        CalleeOrigin::Package {
            package,
            version: String::new(),
        }
    }

    /// Capture per-use facts during the diagnostic walk. See [`UseFacts`].
    /// Opacity capture comes with it, so an opaque call result carries
    /// its reason.
    pub fn enable_use_capture(&mut self) {
        self.use_capture = Some(UseCapture::default());
        if self.opacity.is_none() {
            self.enable_opacity_capture();
        }
    }

    /// Take the use facts of the latest check.
    pub fn take_use_facts(&mut self) -> UseFacts {
        self.use_capture
            .as_mut()
            .map(UseCapture::take)
            .unwrap_or_default()
    }
}

fn definition_of(function: &crate::fn_table::UserFn) -> (String, Span) {
    (function.source_path.clone(), function.definition_span)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_from_one_visit_does_not_outlive_a_disagreeing_visit() {
        let mut checker = Checker::new("a.R");
        checker.source = "fn()\n".to_string();
        checker.enable_use_capture();
        let scope = Scope::default();
        let head_span = Span {
            start: 0,
            end: 2,
            line: 1,
            col: 1,
        };
        let call_span = Span {
            start: 0,
            end: 4,
            line: 1,
            col: 1,
        };
        checker.record_call_head("fn", "fn", "fn", head_span, &scope);
        // First visit attributes `NoStub`; a second visit at the same head
        // without that reason clears the joined opacity attribution.
        checker.record_call_result(
            head_span,
            call_span,
            &RType::unknown(),
            Some(OpacityReason::NoStub),
        );
        checker.record_call_result(head_span, call_span, &RType::unknown(), None);
        let facts = checker.take_use_facts();
        let Some(UseFact::Call(_, call)) = facts.at(head_span.start) else {
            panic!("expected recorded call fact");
        };
        assert!(call.result.mode.is_unknown(), "{call:?}");
        assert_eq!(call.opacity, None, "{call:?}");
    }
}
