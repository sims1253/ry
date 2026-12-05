//! Optional, deliberately narrow reference facts from the diagnostic walk.
//!
//! The inventory rejects syntax; it does not resolve names. Only a binding
//! installed by the semantic walk can supply a definition to a reference.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use ry_core::ast::{Arg, Expr, Param, SourceFile, Stmt};
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use ry_core::{RType, Span};

use crate::infer::span_of;
use crate::infer::vacuous::stmt_span;
use crate::{Checker, Scope, whole_file_span};

mod capture;
#[cfg(test)]
mod tests;

pub(crate) use capture::ReferenceCapture;

/// File-local identity, valid only within one returned facts snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DefinitionId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceDefinitionKind {
    Assignment,
    Formal,
}

/// A declaration installed by the diagnostic walk, with original-source spans.
#[derive(Debug, Clone)]
pub struct ReferenceDefinition {
    pub id: DefinitionId,
    pub name: String,
    pub scope_span: Span,
    pub span: Span,
    pub kind: ReferenceDefinitionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceResolution {
    Resolved,
    Ambiguous,
    Unresolved,
    Unsupported,
}

/// One primary restriction, not an exhaustive explanation. See docs/facts.md
/// for stable codes and deterministic precedence. Spans use original bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferenceBlocker {
    pub kind: &'static str,
    pub cause: &'static str,
    pub span: Option<Span>,
    pub scope_span: Span,
}

impl ReferenceBlocker {
    fn inherited(self) -> Self {
        Self {
            kind: "inherited_scope",
            ..self
        }
    }
}

/// An original-source value occurrence, never a scope-exit snapshot.
#[derive(Debug, Clone)]
pub struct ReferenceRecord {
    pub name: String,
    pub span: Span,
    pub resolution: ReferenceResolution,
    pub definition: Option<DefinitionId>,
    pub type_at_reference: Option<RType>,
    pub reason: Option<&'static str>,
    pub blocker: Option<ReferenceBlocker>,
}

#[derive(Debug, Clone, Default)]
pub struct ReferenceFacts {
    pub definitions: Vec<ReferenceDefinition>,
    pub references: Vec<ReferenceRecord>,
}

#[derive(Debug, Clone)]
pub(crate) struct BindingProvenance {
    definition: DefinitionId,
    owner: Span,
    type_known: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ScopeProvenance {
    pub(crate) owner: Span,
    pub(crate) after_unsafe_read: bool,
    pub(crate) unsafe_read_blocker: Option<ReferenceBlocker>,
    pub(crate) bindings: HashMap<String, BindingProvenance>,
}

impl ScopeProvenance {
    pub(crate) fn invalidate_all(&mut self) {
        self.bindings.clear();
        if !self.after_unsafe_read {
            self.unsafe_read_blocker = Some(ReferenceBlocker {
                kind: "semantic_effect",
                cause: "unknown_effect",
                span: None,
                scope_span: self.owner,
            });
        }
        self.after_unsafe_read = true;
    }

    pub(crate) fn invalidate(&mut self, name: &str) {
        if !self.bindings.is_empty() {
            self.bindings.remove(name);
        }
    }
}

impl Checker {
    /// Opt into conservative reference facts from the final diagnostic walk.
    pub fn enable_reference_capture(&mut self) {
        self.capture_references = true;
    }

    /// Take this file's most recent reference snapshot. Disabled by default.
    pub fn take_reference_facts(&mut self) -> ReferenceFacts {
        self.reference_capture
            .take()
            .map(|capture| capture.finish())
            .unwrap_or_default()
    }

    pub(crate) fn start_reference_scope(&self, scope: &mut Scope, owner: Span) {
        if self.reference_capture.is_none() || self.discarding {
            return;
        }
        if let Some(provenance) = scope.reference_provenance.as_mut() {
            provenance.owner = owner;
        } else {
            scope.reference_provenance = Some(Box::new(ScopeProvenance {
                owner,
                after_unsafe_read: false,
                unsafe_read_blocker: None,
                bindings: HashMap::new(),
            }));
        }
    }

    pub(crate) fn enable_eager_reference_argument(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &Scope,
        call_span: Span,
    ) {
        if self.discarding {
            return;
        }
        let Some(argument_span) = self
            .reference_capture
            .as_ref()
            .and_then(|capture| capture.eager_argument_candidates.get(&call_span))
            .copied()
        else {
            return;
        };
        let Expr::Ident { name, .. } = func else {
            return;
        };
        // The nomination is deliberately limited to literal base::length.
        // Normal argument inference is not evidence of R evaluation order.
        if name != "base::length"
            || !matches!(
                self.special_call_provenance(name, func, name, "length", "base", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
            || crate::infer::quoting::forced_argument(self, func, args)
                .is_none_or(|argument| span_of(argument) != argument_span)
        {
            return;
        }
        let Some(provenance) = scope.reference_provenance.as_ref() else {
            return;
        };
        let occurrence = self
            .reference_capture
            .as_mut()
            .unwrap()
            .occurrences
            .get_mut(&argument_span);
        if let Some(occurrence) = occurrence
            && occurrence.owner == provenance.owner
        {
            occurrence.eligible = true;
        }
    }

    pub(crate) fn reference_value_known(&self, value: &Expr, scope: &Scope) -> bool {
        match value {
            Expr::Logical(..)
            | Expr::Integer(..)
            | Expr::Double(..)
            | Expr::String(..)
            | Expr::Null(..)
            | Expr::Na(..) => true,
            Expr::Ident { name, .. } => scope.reference_provenance.as_ref().is_some_and(|p| {
                p.bindings
                    .get(name)
                    .is_some_and(|b| b.owner == p.owner && b.type_known)
            }),
            _ => false,
        }
    }

    pub(crate) fn install_reference_definition(
        &mut self,
        scope: &mut Scope,
        name: &str,
        span: Span,
        type_known: bool,
    ) {
        if self.discarding {
            return;
        }
        if self.reference_capture.is_none() || scope.reference_provenance.is_none() {
            return;
        }
        scope.journal_reference_binding(name);
        let (Some(capture), Some(provenance)) = (
            self.reference_capture.as_mut(),
            scope.reference_provenance.as_mut(),
        ) else {
            return;
        };
        if provenance.after_unsafe_read || !capture.eligible_scopes.contains(&provenance.owner) {
            return;
        }
        let Some(&definition) = capture.declarations.get(&span) else {
            return;
        };
        let declaration = &capture.definitions[definition.0 as usize];
        if declaration.scope_span != provenance.owner || declaration.name != name {
            return;
        }
        capture.installed.insert(definition);
        provenance.bindings.insert(
            name.to_string(),
            BindingProvenance {
                definition,
                owner: provenance.owner,
                type_known,
            },
        );
    }

    pub(crate) fn finish_reference_read(&self, name: &str, span: Span, scope: &mut Scope) {
        // A formal, inherited, or untracked read may force arbitrary code.
        // It can mutate this frame or install active bindings for future writes.
        // Only an ordinary value already installed in this scope is safe.
        if self.discarding {
            return;
        }
        let formal = scope.is_parameter(name);
        if let Some(provenance) = scope.reference_provenance.as_mut() {
            let ordinary_local = provenance
                .bindings
                .get(name)
                .is_some_and(|binding| binding.owner == provenance.owner);
            if formal || !ordinary_local {
                if !provenance.after_unsafe_read {
                    provenance.unsafe_read_blocker = Some(ReferenceBlocker {
                        kind: "prior_read",
                        cause: "unsafe_read",
                        span: Some(span),
                        scope_span: provenance.owner,
                    });
                }
                provenance.after_unsafe_read = true;
                scope.clear_reference_bindings();
            }
        }
    }

    pub(crate) fn observe_reference(
        &mut self,
        name: &str,
        span: Span,
        scope: &Scope,
        ty: Option<&RType>,
        unresolved: bool,
    ) {
        if self.discarding {
            return;
        }
        let (Some(capture), Some(provenance)) = (
            self.reference_capture.as_mut(),
            scope.reference_provenance.as_ref(),
        ) else {
            return;
        };
        let Some(occurrence) = capture.occurrences.get_mut(&span) else {
            return;
        };
        if !occurrence.eligible
            || occurrence.owner != provenance.owner
            || occurrence.record.name != name
        {
            return;
        }
        let (resolution, definition, type_at_reference, reason) = if provenance.after_unsafe_read {
            (
                ReferenceResolution::Unsupported,
                None,
                None,
                Some("after_unsafe_read"),
            )
        } else if scope.data_mask_unknown || scope.has_open_search_path() {
            (
                ReferenceResolution::Unsupported,
                None,
                None,
                Some("unknown_environment"),
            )
        } else if let Some(ty) = ty {
            match provenance.bindings.get(name) {
                Some(binding) if binding.owner == provenance.owner => (
                    ReferenceResolution::Resolved,
                    Some(binding.definition),
                    Some(if binding.type_known {
                        ty.clone()
                    } else {
                        RType::unknown()
                    }),
                    None,
                ),
                Some(_) => (
                    ReferenceResolution::Unsupported,
                    None,
                    None,
                    Some("deferred_capture"),
                ),
                None => (
                    ReferenceResolution::Unsupported,
                    None,
                    None,
                    Some("untracked_binding"),
                ),
            }
        } else if unresolved {
            (
                ReferenceResolution::Unresolved,
                None,
                None,
                Some("unbound_name"),
            )
        } else {
            (
                ReferenceResolution::Unsupported,
                None,
                None,
                Some("untracked_lookup"),
            )
        };
        let blocker = if reason == Some("after_unsafe_read") {
            provenance.unsafe_read_blocker
        } else {
            None
        };
        if occurrence.observed
            && (occurrence.record.resolution != resolution
                || occurrence.record.definition != definition
                || occurrence.record.type_at_reference != type_at_reference)
        {
            occurrence.record.resolution = ReferenceResolution::Ambiguous;
            occurrence.record.definition = None;
            occurrence.record.type_at_reference = None;
            occurrence.record.reason = Some("conflicting_observations");
            occurrence.record.blocker = None;
        } else if !occurrence.observed {
            occurrence.record.resolution = resolution;
            occurrence.record.definition = definition;
            occurrence.record.type_at_reference = type_at_reference;
            occurrence.record.reason = reason;
            occurrence.record.blocker = blocker;
        }
        occurrence.observed = true;
    }
}
