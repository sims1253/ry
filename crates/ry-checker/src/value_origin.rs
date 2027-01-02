//! Sound value-origin provenance for diagnostic `related` locations (#581).
//!
//! Origins are recorded strictly from actual bindings, formals, proven project
//! function definitions, and proven S4 `setClass()` calls during inference --
//! never by lexical name search or `dump-facts` heuristics. When control flow
//! merges disagreeing origins or an effect invalidates bindings, origins are
//! dropped rather than guessed.

use crate::definitions::Callee;
use crate::infer::call::callee_name;
use crate::infer::semantic_argument_name;
use crate::{Checker, Related, Scope, UserFn};
use ry_core::Span;
use ry_core::ast::{Expr, IndexKind, Param};
use ry_core::types::Mode;
use std::sync::Arc;

fn param_identifier_span(param: &Param) -> Span {
    Span {
        end: param.span.start + param.name.len(),
        ..param.span
    }
}

/// What syntactic construct produced a proven value or schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ValueOriginKind {
    /// A variable binding (`x <- expr`, `x = expr`, `for (x in ...)`).
    Binding { name: String },
    /// A function formal parameter (`function(x)`).
    Parameter { name: String },
    /// A proven project function whose return value is used here.
    FunctionReturn { name: String },
    /// A proven S4 class definition (`setClass(...)`).
    S4Class { name: String },
}

/// One proven source location, optionally carrying a single upstream provenance
/// hop (for example, `x <- helper()` links both `x`'s assignment and `helper`'s
/// definition).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValueOrigin {
    pub(crate) path: Arc<str>,
    pub(crate) span: Span,
    pub(crate) kind: ValueOriginKind,
    pub(crate) via: Option<Box<ValueOrigin>>,
}

impl ValueOrigin {
    pub(crate) fn binding(
        path: Arc<str>,
        span: Span,
        name: &str,
        via: Option<ValueOrigin>,
    ) -> Self {
        Self {
            path,
            span,
            kind: ValueOriginKind::Binding {
                name: name.to_string(),
            },
            via: via.map(Box::new),
        }
    }

    pub(crate) fn parameter(path: Arc<str>, param: &Param) -> Self {
        Self {
            path,
            span: param_identifier_span(param),
            kind: ValueOriginKind::Parameter {
                name: param.name.clone(),
            },
            via: None,
        }
    }

    pub(crate) fn function_return(function: &UserFn, display_name: &str) -> Self {
        Self {
            path: Arc::from(function.source_path.as_str()),
            span: function.definition_span,
            kind: ValueOriginKind::FunctionReturn {
                name: display_name.to_string(),
            },
            via: None,
        }
    }

    pub(crate) fn s4_class(path: &str, span: Span, class_name: &str) -> Self {
        Self {
            path: Arc::from(path),
            span,
            kind: ValueOriginKind::S4Class {
                name: class_name.to_string(),
            },
            via: None,
        }
    }

    pub(crate) fn to_related(&self) -> Related {
        let message = match &self.kind {
            ValueOriginKind::Binding { name } => format!("`{name}` is assigned here"),
            ValueOriginKind::Parameter { name } => {
                format!("`{name}` is declared as a parameter here")
            }
            ValueOriginKind::FunctionReturn { name } => format!("`{name}` is defined here"),
            ValueOriginKind::S4Class { name } => format!("class `{name}` is defined here"),
        };
        Related {
            path: self.path.to_string(),
            span: self.span,
            message,
        }
    }

    /// Append this origin (and its optional single upstream hop) to `out`.
    pub(crate) fn push_related(&self, out: &mut Vec<Related>) {
        out.push(self.to_related());
        if let Some(via) = &self.via {
            // Avoid recursing beyond one hop if anything ever nests.
            out.push(via.to_related());
        }
    }
}

/// Format a project function's formal parameter (or its definition span if the
/// parameter span is unavailable) as a [`Related`] entry.
pub(crate) fn user_param_related(
    function: &UserFn,
    param_index: usize,
    param_name: &str,
    call_label: &str,
) -> Related {
    if let Some(param) = function
        .source_params
        .get(param_index)
        .filter(|param| param.name == param_name)
    {
        Related {
            path: function.source_path.clone(),
            span: param_identifier_span(param),
            message: format!("`{param_name}` is declared here"),
        }
    } else {
        Related {
            path: function.source_path.clone(),
            span: function.definition_span,
            message: format!("`{call_label}` is defined here"),
        }
    }
}

impl Checker {
    /// Whether value-origin provenance should be recorded during this walk:
    /// true during pass 3 (`!self.discarding`) and during top-level `source()`
    /// expansion in script-entrypoint mode (which sets `discarding = true` to
    /// suppress re-emitting diagnostics for the sourced file).
    pub(crate) fn tracking_value_origins(&self) -> bool {
        !self.discarding
            || self
                .script_entrypoint
                .as_ref()
                .is_some_and(|state| !state.in_refinement_walk() && !state.in_fn_body())
    }

    /// Return the proven origin of `expr` evaluated in `scope`, or `None` when
    /// the value is a literal, unknown, shadowed by a data mask, or lacks a
    /// sound single provenance.
    pub(crate) fn value_origin_for_expr(&self, expr: &Expr, scope: &Scope) -> Option<ValueOrigin> {
        if !self.tracking_value_origins() || scope.uncertainty.effects {
            return None;
        }
        match expr {
            Expr::Ident { name, .. } => {
                if self.ident_shadowed_by_data_mask(name, scope) {
                    return None;
                }
                scope.value_origin(name).cloned()
            }
            Expr::Call { func, .. } => self.proven_call_function_origin(func, scope),
            Expr::Index {
                base,
                kind: IndexKind::Dollar | IndexKind::Double,
                ..
            } => self.value_origin_for_expr(base, scope),
            _ => None,
        }
    }

    /// Upstream origin to attach to a binding assigned from `rhs`. Avoids
    /// cloning when `rhs` is a literal or unproven expression; drops `via`'s
    /// own nested `via` so chains stay strictly bounded at depth 1.
    pub(crate) fn binding_via_origin(&self, rhs: &Expr, scope: &Scope) -> Option<ValueOrigin> {
        let mut origin = self.value_origin_for_expr(rhs, scope)?;
        origin.via = None;
        Some(origin)
    }

    /// Resolve the defining location of a call `func(...)` when `func`
    /// provably selects a single project `UserFn`. Never fabricates locations
    /// for base, CRAN, or typeshed functions.
    fn proven_call_function_origin(&self, func: &Expr, scope: &Scope) -> Option<ValueOrigin> {
        let raw_name = callee_name(func)?;
        let semantic_name = scope.function_alias(&raw_name).unwrap_or(&raw_name);
        let callee = Callee::parse(semantic_name);
        let lookup_name = callee.member();
        let qualified = callee.is_qualified();

        if !qualified && scope.is_parameter(lookup_name) {
            return None;
        }
        let function = self.call_head_project_function(semantic_name, lookup_name, scope)?;
        if !qualified {
            if self.script_entrypoint.is_some() {
                if !self.script_entrypoint_binds(lookup_name, function, scope) {
                    return None;
                }
            } else {
                let single_global = self.fn_table.functions.has_single_definition(lookup_name)
                    && scope.get(lookup_name).is_none()
                    && !scope.is_lexical_function(lookup_name);
                let exact_local = function.source_path == self.path
                    && scope.lexical_definition(lookup_name) == Some(function.definition_span);
                if !single_global && !exact_local {
                    return None;
                }
            }
        } else if !self.fn_table.functions.has_single_definition(lookup_name) {
            // Do not guess provenance when a qualified callee has multiple
            // definitions or an unstable contract.
            return None;
        }
        Some(ValueOrigin::function_return(
            function,
            semantic_argument_name(lookup_name),
        ))
    }

    fn ident_shadowed_by_data_mask(&self, name: &str, scope: &Scope) -> bool {
        let is_function = scope.get(name).is_some_and(|ty| ty.mode == Mode::Function);
        if is_function && scope.unseen_callee_argument {
            return true;
        }
        let Some(mask) = scope.data_mask.as_ref() else {
            return false;
        };
        if mask.columns.contains(name) {
            return true;
        }
        if is_function && mask.columns_first {
            return true;
        }
        let shadows_entry = scope.data_mask_shadows_entry_binding(name);
        (scope.data_mask_unknown && shadows_entry) || (mask.columns_first && shadows_entry)
    }
}
