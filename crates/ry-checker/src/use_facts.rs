//! Per-use facts for editor hover: the type an identifier has where it is
//! read, and what a call head resolves to. Captured only on request, during
//! the diagnostic walk, so batch checks pay nothing.

use crate::resolve::{BASE_DATABASE_PACKAGES, split_qualified};
use crate::{Checker, OpacityReason, Scope};
use ry_core::Span;
use ry_core::types::RType;
use std::collections::HashMap;

/// What the checker knew at each use site of one file, sorted by span.
#[derive(Clone, Debug, Default)]
pub struct UseFacts {
    /// Identifier reads and the type each had there, joined over every
    /// visit of the site.
    pub reads: Vec<(Span, RType)>,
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
    Read(Span, &'a RType),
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
    /// Why `result` is opaque, when ry can attribute it (#809).
    pub opacity: Option<OpacityReason>,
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
    reads: HashMap<Span, RType>,
    /// Each head with what the visits so far observed: none until a walk
    /// finishes the call.
    calls: HashMap<Span, (CallFact, Option<Observed>)>,
}

/// The joined result of every finished visit of one call, and the opacity
/// reason they all agree on.
struct Observed {
    result: RType,
    opacity: Option<OpacityReason>,
}

impl UseCapture {
    pub(crate) fn clear(&mut self) {
        self.reads.clear();
        self.calls.clear();
    }

    pub(crate) fn take(&mut self) -> UseFacts {
        let mut reads: Vec<_> = self.reads.drain().collect();
        reads.sort_by_key(|(span, _)| (span.start, span.end));
        let mut calls: Vec<_> = self
            .calls
            .drain()
            .map(|(span, (mut call, observed))| {
                if let Some(observed) = observed {
                    call.result = observed.result;
                    call.opacity = observed.opacity.filter(|_| call.result.mode.is_unknown());
                }
                (span, call)
            })
            .collect();
        calls.sort_by_key(|(span, _)| (span.start, span.end));
        UseFacts { reads, calls }
    }
}

impl Checker {
    /// Whether `span` spells `name` in the source, so the site is one the
    /// user wrote rather than one a rewrite synthesized. Spacing and name
    /// quotes do not count: `` `f` ``, `"f"` and `pkg :: f` spell their
    /// bare forms.
    fn written_as(&self, span: Span, name: &str) -> bool {
        fn spelling(text: &str) -> impl Iterator<Item = char> + '_ {
            text.chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, '`' | '"' | '\''))
        }
        self.source
            .get(span.start..span.end)
            .is_some_and(|written| spelling(written).eq(spelling(name)))
    }

    /// Record the type an identifier read had.
    pub(crate) fn record_read(&mut self, name: &str, span: Span, ty: &RType) {
        // Cheap when capture is off: batch checks take this path.
        if self.use_capture.is_none() || self.discarding || !self.written_as(span, name) {
            return;
        }
        if let Some(capture) = &mut self.use_capture {
            capture
                .reads
                .entry(span)
                .and_modify(|previous| {
                    *previous = std::mem::replace(previous, RType::unknown()).join(ty.clone());
                })
                .or_insert_with(|| ty.clone());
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
                opacity: None,
            };
            capture.calls.insert(span, (call, None));
        }
    }

    /// Join `result` into the call fact recorded for the head at `span`,
    /// with the reason it is opaque when the walk attributed one.
    pub(crate) fn record_call_result(
        &mut self,
        span: Span,
        result: &RType,
        opacity: Option<OpacityReason>,
    ) {
        if self.discarding {
            return;
        }
        if let Some(capture) = &mut self.use_capture
            && let Some((_, observed)) = capture.calls.get_mut(&span)
        {
            // A reason stands only if every visit gives it: a visit that
            // resolved the head differently leaves the join unexplained.
            *observed = Some(match observed.take() {
                Some(previous) => Observed {
                    result: previous.result.join(result.clone()),
                    opacity: previous.opacity.filter(|reason| opacity == Some(*reason)),
                },
                None => Observed {
                    result: result.clone(),
                    opacity,
                },
            });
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
        let supplies = |typeshed: &ry_typeshed::Typeshed| {
            typeshed
                .functions
                .values()
                .any(|candidate| std::ptr::eq(candidate, signature))
        };
        let qualifier = split_qualified(name).map(|(package, _)| package);
        let imported = self.imported_from.get(name).map(String::as_str);
        let package = qualifier
            .into_iter()
            .chain(imported)
            .chain(self.search_path(&self.bare_loaded))
            .find(|package| self.package_typeshed(package).is_some_and(supplies));
        if let Some(package) = package {
            let version = self
                .package_typeshed(package)
                .map(|typeshed| typeshed.version.clone())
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
