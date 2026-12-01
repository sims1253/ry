//! Local type inference + diagnostics.
//!
//! v1 scope: single-file, inference-only, NSE-opaque. We walk statements
//! top-down, maintaining a per-scope binding table `name -> RType`.
//!
//! v2 additions: interprocedural function-return inference via a
//! module-level FnTable and a fixpoint loop. The first pass collects
//! function definitions; subsequent passes refine each function's inferred
//! return type until stable (or the depth cap is hit).

// Not vestigial: collapsible-if sites remain in infer/,
// higher_order.rs, and collect.rs.
#![allow(clippy::collapsible_if)]

mod box_imports;
mod collect;
mod declaration_check;
mod definitions;
pub mod diagnostics;
mod fixpoint;
pub mod format;
pub mod frontend;
mod higher_order;
mod infer;
mod literal_values;
mod nse;
pub mod post_process;
pub mod project;
mod reference_facts;
mod resolve;
mod scope_journal;
pub use reference_facts::{
    DefinitionId, ReferenceBlocker, ReferenceDefinition, ReferenceDefinitionKind, ReferenceFacts,
    ReferenceRecord, ReferenceResolution,
};
pub mod rules;
mod scoped_policy;
pub use scoped_policy::ScopedRulePolicy;
pub mod semantic_lists;
pub mod typehint;

pub use declaration_check::append_diagnostics as append_declaration_diagnostics;
pub use declaration_check::{DeclarationFinding, DeclarationFindingKind};
pub use project::Project;
// Re-export the diagnostic data types and suppression helpers at the
// crate root for back-compat (callers and tests reference
// `ry_checker::{Severity, Diagnostic, ...}` directly).
pub use diagnostics::{
    Confidence, Diagnostic, MAX_RELATED, Related, Severity, SeverityFilter, Suppression,
    SuppressionKind, SuppressionOrigin, apply_filter_to_diagnostics,
    filter_suppressed_with_comments, has_file_suppression_from_comments, is_suppressed,
    parse_suppressions_from_comments,
};
pub use post_process::PostProcess;

// These builders live here, not in ry-config, because ry-checker depends
// on ry-config and the reverse direction would be a cycle.

/// Build a [`SeverityFilter`] from the `error`, `warn`, and `ignore`
/// rule lists in a config.
pub fn build_filter(error: &[String], warn: &[String], ignore: &[String]) -> SeverityFilter {
    let mut f = SeverityFilter::default();
    for e in error {
        f.add_error(e);
    }
    for w in warn {
        f.add_warn(w);
    }
    for i in ignore {
        f.add_ignore(i);
    }
    f
}

/// Convenience: build a [`SeverityFilter`] directly from a config's
/// `error`, `warn`, `ignore`, `select`, `extend_select`, and `preview` fields.
pub fn filter_from_config(cfg: &ry_config::Config) -> SeverityFilter {
    let mut filter = build_filter(&cfg.error, &cfg.warn, &cfg.ignore);
    if cfg.preview {
        filter.enable_preview();
    }
    if let Some(select) = &cfg.select {
        filter.begin_selection();
        for rule in select {
            filter.add_select(rule);
        }
    }
    for rule in &cfg.extend_select {
        filter.add_extend_select(rule);
    }
    filter
}

use crate::definitions::{Callee, Definitions, FunctionId};
use crate::infer::semantic_argument_name;
use ry_core::Span;
use ry_core::ast::*;
use ry_core::types::{ClassVector, ColumnSchema, FunctionSignature, Length, Mode, RType};
use ry_typeshed::{
    AssertionProvenanceKind, AssertionSpec, AtomicMode, CallbackArg, ConditionalScopeEffect,
    DefaultCurrentScope, EvalMode, FunctionSig, Globals, HigherOrderResultKind, HigherOrderSpec,
    InjectionMode, JsonLength, JsonMode, JsonRType, ParamSpec, ReturnLengthSpec, ReturnModeSpec,
    ReturnSlot, ReturnSpec, SchemaEffect, ScopeEffect, Typeshed, is_known_package, known_packages,
    load_base_cached, package_has_injects, package_has_s3_methods, package_stub,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

fn string_literals(expr: &Expr) -> Vec<String> {
    match expr {
        Expr::String(value, _) => vec![value.clone()],
        Expr::Call { func, args, .. } if is_c_call_head(func) => args
            .iter()
            .flat_map(|arg| string_literals(&arg.value))
            .collect(),
        _ => Vec::new(),
    }
}

fn ident_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident { name, .. } => Some(name),
        _ => None,
    }
}

/// `c` or a namespace-qualified `base::c` in call position.
fn is_c_call_head(func: &Expr) -> bool {
    ident_name(func).is_some_and(|name| crate::semantic_lists::bare_name(name) == "c")
}

fn binding_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name),
        _ => None,
    }
}

fn is_na_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Na(_, _))
}

/// The package a `library()` / `require()` call attaches, delegating to the
/// shared workspace helper so CLI/workspace and checker agree on
/// `character.only`, named `package = ...`, and `base::` qualification (#925).
fn attached_package_name(args: &[Arg]) -> Option<&str> {
    ry_workspace::attached_package_name(args)
}

fn non_divisible_recycling(lhs: Length, rhs: Length) -> Option<(usize, usize)> {
    let known = |length| match length {
        Length::One => Some(1),
        Length::Known(n) => Some(n),
        Length::Zero | Length::Unknown | Length::Nonempty | Length::AtLeast(_) => None,
    };
    let (a, b) = (known(lhs)?, known(rhs)?);
    if a > 1 && b > 1 && a.max(b) % a.min(b) != 0 {
        Some((a, b))
    } else {
        None
    }
}

fn assigned_column_name(kind: IndexKind, args: &[Arg]) -> Option<&str> {
    match kind {
        IndexKind::Dollar => args.first().and_then(|arg| arg.name.as_deref()),
        IndexKind::Double => match args.first().map(|arg| &arg.value) {
            Some(Expr::String(name, _)) => Some(name.as_str()),
            _ => None,
        },
        IndexKind::Single | IndexKind::Slot => None,
    }
}

/// Where a subassignment write lands relative to the existing elements.
enum Extent {
    /// Inside the existing elements: the length does not change.
    Within,
    /// Reaches at least this 1-based position.
    Reaches(usize),
    /// Adds one name the schema does not already hold.
    NewName,
    /// The name may already be present, so the length may or may not grow
    /// by one.
    MaybeNewName,
    /// `$<- NULL` removes the name, which may shrink the value.
    DeleteName,
    /// The subscript shape proves nothing about the length.
    Unknown,
}

/// Whether a write's name can be shown to exist already.
#[derive(Clone, Copy)]
pub(crate) enum NamePresence {
    Present,
    Absent,
    Unknown,
}

/// Classify a name against a value's schema. An empty value and a complete
/// schema prove absence; anything else may already hold the name.
pub(crate) fn name_presence(base: &RType, name: &str) -> NamePresence {
    if base
        .columns
        .as_ref()
        .is_some_and(|schema| schema.get(name).is_some())
    {
        NamePresence::Present
    } else if base.length.exact() == Some(0)
        || base.columns.as_ref().is_some_and(|schema| schema.complete)
    {
        NamePresence::Absent
    } else {
        NamePresence::Unknown
    }
}

/// Whether a replacement value may be NULL, which deletes the element
/// instead of storing it.
pub(crate) fn may_delete_element(value: &RType) -> bool {
    matches!(value.mode, Mode::Null)
        || value.mode.is_unknown()
        || value.members.as_ref().is_some_and(|members| {
            members
                .iter()
                .any(|member| member.mode.is_unknown() || matches!(member.mode, Mode::Null))
        })
}

/// The canonical [`Length`] for an exact element count.
pub(crate) fn exact_length(length: usize) -> Length {
    match length {
        0 => Length::Zero,
        1 => Length::One,
        length => Length::Known(length),
    }
}

/// The result type of one classless subassignment write (`x[i] <- v`,
/// `x[[i]] <- v`, or `x$a <- v`) under base replacement semantics.
///
/// R joins the storage mode upward to hold the replacement, a named write
/// extends `names`, and a positive subscript extends the vector to reach
/// it. Shapes that prove nothing about the touched positions keep a
/// widened length, so exported facts stay sound (#839). `$<-` on an
/// atomic vector coerces it to a list with a warning; RY061's `$` error
/// belongs to the read side, so a write never raises it (#840).
fn type_after_classless_subassignment(
    base: &RType,
    kind: IndexKind,
    args: &[Arg],
    value: &RType,
) -> RType {
    let literal = |expr: &Expr| match expr {
        Expr::Integer(n, _) => Some(*n),
        Expr::Double(n, _) if n.is_finite() && n.fract() == 0.0 => Some(*n as i64),
        // A negative subscript never extends the vector; R spells it as a
        // unary minus over a literal, not as a negative literal.
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr,
            ..
        } => match expr.as_ref() {
            Expr::Integer(n, _) => n.checked_neg(),
            Expr::Double(n, _) if n.is_finite() && n.fract() == 0.0 => (*n as i64).checked_neg(),
            _ => None,
        },
        _ => None,
    };
    let name: Option<String> = match kind {
        IndexKind::Dollar => args
            .first()
            .and_then(|arg| arg.name.as_deref())
            .map(str::to_owned),
        IndexKind::Single | IndexKind::Double => {
            // `x[c("a")] <- v` names one element, like `x["a"] <- v`.
            // A multi-element character subscript may add several names,
            // which the single-name length rule cannot count.
            let names = args
                .first()
                .map(|arg| string_literals(&arg.value))
                .unwrap_or_default();
            match names.as_slice() {
                [name] => Some(name.clone()),
                _ => None,
            }
        }
        IndexKind::Slot => return RType::unknown(),
    };
    let presence = name.as_deref().map(|name| name_presence(base, name));
    // `x$a <- NULL` drops the element instead of storing it; a value that
    // may be NULL either drops or replaces it.
    let definitely_null = matches!(value.mode, Mode::Null);
    // An unknown value may be NULL too, as the list path in
    // `assign_index_target` already assumes.
    let may_delete = may_delete_element(value);
    if definitely_null
        && matches!(kind, IndexKind::Single | IndexKind::Double)
        && !matches!(base.mode, Mode::Null)
    {
        // `x[i] <- NULL` on an atomic vector is an error, not a shape.
        return RType::unknown();
    }
    let extent = if let Some(presence) = presence {
        match (kind, presence, may_delete) {
            // `$<- NULL` removes the name after coercing the LHS to a list.
            (IndexKind::Dollar, _, true) => Extent::DeleteName,
            // A non-list atomic element cannot hold NULL; the write errors
            // instead, so widen rather than keep a stale shape.
            (_, _, true) => Extent::Unknown,
            (_, NamePresence::Present, false) => Extent::Within,
            (_, NamePresence::Absent, false) => Extent::NewName,
            (_, NamePresence::Unknown, false) => Extent::MaybeNewName,
        }
    } else if may_delete {
        Extent::Unknown
    } else {
        match kind {
            IndexKind::Single => match args {
                [arg] if arg.name.is_none() => position_extent(literal(&arg.value)),
                _ => Extent::Unknown,
            },
            // `x[[i, j]] <- v` uses recursive-list semantics the
            // single-literal view cannot prove.
            // A named subscript selects an array dimension rather than a
            // position, which the single-literal view cannot prove.
            IndexKind::Double => match args {
                [arg] if arg.name.is_none() => position_extent(literal(&arg.value)),
                _ => Extent::Unknown,
            },
            IndexKind::Dollar | IndexKind::Slot => Extent::Unknown,
        }
    };

    let mut result = base.clone();
    result.value_facts = ry_core::types::ValueFacts::default();
    result.mode = match kind {
        // `$<- NULL` on a NULL or atomic base stays NULL; `$<-` with a
        // value coerces an atomic LHS to a list with a warning.
        IndexKind::Dollar | IndexKind::Double
            if matches!(base.mode, Mode::Null) && definitely_null =>
        {
            Mode::Null
        }
        // A value that may be NULL leaves either NULL or a list.
        IndexKind::Dollar | IndexKind::Double if matches!(base.mode, Mode::Null) && may_delete => {
            Mode::Opaque
        }
        // Any other write into a NULL base builds a list.
        IndexKind::Dollar | IndexKind::Double if matches!(base.mode, Mode::Null) => Mode::List,
        // A whole vector in one `[[<-` element also turns an atomic
        // vector into a list.
        IndexKind::Double => match value.mode {
            Mode::List | Mode::Function | Mode::Environment | Mode::Language => Mode::List,
            other => base.mode.combine_result(other),
        },
        IndexKind::Single => base.mode.combine_result(value.mode),
        // `x$a <- v` coerces an atomic LHS to a list with a warning. The
        // warning is a runtime event, so no static diagnostic is emitted.
        IndexKind::Dollar => Mode::List,
        IndexKind::Slot => return RType::unknown(),
    };
    let old = base.length;
    if result.mode == Mode::Null && definitely_null {
        // `NULL[...] <- NULL` keeps NULL regardless of the subscript.
        result.length = Length::Zero;
        return result;
    }
    result.length = match extent {
        Extent::Within => old,
        Extent::Unknown => Length::Unknown,
        Extent::MaybeNewName => Length::lower_bound(old.min_possible()),
        Extent::DeleteName => {
            // Only a definitely NULL value shrinks the length by one. A
            // value that may be NULL either deletes the element or replaces
            // it, and a replacement of an absent name extends the vector.
            if definitely_null {
                match presence {
                    Some(NamePresence::Present) => match old.exact() {
                        Some(length) => exact_length(length.saturating_sub(1)),
                        None => Length::lower_bound(old.min_possible().saturating_sub(1)),
                    },
                    Some(NamePresence::Absent) => old,
                    _ => Length::lower_bound(old.min_possible().saturating_sub(1)),
                }
            } else {
                let floor = match presence {
                    Some(NamePresence::Absent) => old.min_possible(),
                    _ => old.min_possible().saturating_sub(1),
                };
                Length::lower_bound(floor)
            }
        }
        Extent::Reaches(position) => match old.exact() {
            Some(length) => exact_length(length.max(position)),
            None => Length::lower_bound(old.min_possible().max(position)),
        },
        Extent::NewName => match old.exact() {
            Some(length) => exact_length(length.saturating_add(1)),
            None => Length::lower_bound(old.min_possible().saturating_add(1)),
        },
    };
    match (kind, name, may_delete) {
        // Only `$<- NULL` removes a name. `x[["a"]] <- NULL` on an atomic
        // vector errors instead, so its maybe-NULL value is an ordinary
        // named write on the branch that runs.
        (IndexKind::Dollar, Some(name), true) => {
            // If the value may also be a replacement, the record may still
            // hold the name, so its schema is no longer complete.
            if let Some(schema) = result.columns.as_ref() {
                let mut schema = (**schema).clone();
                schema.columns.retain(|(column, _)| column != &name);
                if !matches!(value.mode, Mode::Null) {
                    schema.complete = false;
                }
                result = result.with_columns(Arc::new(schema));
            }
            result
        }
        (_, Some(name), _) => {
            // Coercing an atomic receiver changes every element's mode, so
            // the recorded types of untouched names are stale.
            if !matches!(result.mode, Mode::List | Mode::Null) && result.mode != base.mode {
                if let Some(schema) = result.columns.as_ref() {
                    let mut schema = (**schema).clone();
                    for (_, column) in &mut schema.columns {
                        *column = RType::scalar(result.mode);
                    }
                    result = result.with_columns(Arc::new(schema));
                }
            }
            let mut updated = type_with_assigned_column(result, &name, value.clone());
            if may_delete && let Some(schema) = updated.columns.as_ref() {
                let mut schema = (**schema).clone();
                schema.complete = false;
                updated = updated.with_columns(Arc::new(schema));
            }
            updated
        }
        // A positional write keeps the names it does not replace, so a
        // known name still proves presence. When the write also changed
        // the mode, the recorded element types are stale: drop the schema
        // rather than export them.
        (_, None, _) => {
            if result.mode != base.mode {
                result.columns = None;
            }
            result
        }
    }
}

/// Where a subscript literal lands, capping the claim at R's integer
/// subscript range: a larger literal makes the write an error, not a
/// vector of that length.
fn position_extent(position: Option<i64>) -> Extent {
    match position {
        Some(position) if position > 0 && position <= i64::from(i32::MAX) => {
            Extent::Reaches(position as usize)
        }
        Some(position) if position > 0 => Extent::Unknown,
        // Zero and negative subscripts never extend the vector.
        Some(_) => Extent::Within,
        None => Extent::Unknown,
    }
}

fn type_with_assigned_column(mut base: RType, name: &str, value: RType) -> RType {
    let mut schema = base
        .columns
        .as_ref()
        .map(|schema| (**schema).clone())
        .unwrap_or_default();
    if let Some((_, existing)) = schema.columns.iter_mut().find(|(col, _)| col == name) {
        *existing = value;
    } else {
        schema.columns.push((name.to_string(), value));
    }
    if matches!(base.mode, Mode::Null) {
        base.mode = Mode::List;
    }
    base.with_columns(Arc::new(schema))
}

/// Returns `Some((generic, class))` if `name` matches the S3 method
/// naming convention `<generic>.<class>` and `<generic>` is in the
/// curated stub-data or group-member generic tables. Longest match wins
/// (handles rare multi-segment cases).
fn split_s3_method_name(name: &str, globals: &Globals) -> Option<(String, String)> {
    if globals
        .s3_split_denylist
        .iter()
        .any(|denied| denied == name)
    {
        return None;
    }
    let mut best: Option<(String, String)> = None;
    for generic in globals
        .s3_generics
        .iter()
        .map(String::as_str)
        .chain(semantic_lists::S3_MATH_GENERICS.iter().copied())
        .chain(semantic_lists::S3_SUMMARY_GENERICS.iter().copied())
    {
        if let Some(class) = name
            .strip_prefix(generic)
            .and_then(|rest| rest.strip_prefix('.'))
        {
            if class.is_empty() {
                continue;
            }
            // Prefer the longest matching prefix (more specific).
            let is_better = best.as_ref().is_none_or(|(g, _)| g.len() < generic.len());
            if is_better {
                best = Some((generic.to_string(), class.to_string()));
            }
        }
    }
    best
}

/// Return the dispatch name of a generic whose last statement is
/// `UseMethod("<generic>")`. Statements before it, such as argument
/// validation, leave the method the caller's argument promises (#774).
fn usemethod_generic_name(body: &[Stmt]) -> Option<String> {
    let Some(Stmt::Expr(Expr::Call { func, args, .. })) = body.last() else {
        return None;
    };
    let Expr::Ident { name, .. } = func.as_ref() else {
        return None;
    };
    if name != "UseMethod" {
        return None;
    }
    match args.first().map(|argument| &argument.value) {
        Some(Expr::String(generic, _)) => Some(generic.clone()),
        _ => None,
    }
}

/// Split operator-specific S3 methods such as `+.widget`. These cannot use
/// the dotted-generic helper because the generic itself is punctuation.
fn split_s3_operator_method_name(name: &str) -> Option<(&'static str, String)> {
    use crate::semantic_lists::OPERATORS;
    OPERATORS.iter().find_map(|operator| {
        name.strip_prefix(operator)
            .and_then(|rest| rest.strip_prefix('.'))
            .filter(|class| !class.is_empty())
            .map(|class| (*operator, class.to_string()))
    })
}

/// Whether a file is plausibly sourced into a Shiny application server.
/// This is ry's one built-in ambient-environment extension; user-defined
/// profiles (named, path-glob-triggered) come from `ry.toml`
/// `[[environments]]` and are threaded through the CLI config instead.
fn is_shiny_app_fragment_path(path: &str) -> bool {
    use std::path::Path;

    let path = Path::new(path);
    if path.components().any(|component| {
        component.as_os_str().to_str().is_some_and(|name| {
            name.eq_ignore_ascii_case("shiny") || name.eq_ignore_ascii_case("shinyapp")
        })
    }) {
        return true;
    }

    path.parent().is_some_and(|parent| {
        parent.ancestors().any(|directory| {
            ["app.R", "server.R", "ui.R"]
                .iter()
                .any(|entry| directory.join(entry).is_file())
        })
    })
}

/// Built-in runtime names supplied to this file by path-based host detection.
/// Consumers of analysis snapshots can include this effective environment in
/// cache identities. Detection reads Shiny marker files but never executes R.
pub fn builtin_environment_bindings(path: &str) -> &'static [&'static str] {
    if is_shiny_app_fragment_path(path) {
        crate::semantic_lists::BUILTIN_ENVIRONMENT_BINDINGS
    } else {
        &[]
    }
}

/// The enclosing frame as it stood when a child frame was entered. The
/// persistent maps make this snapshot O(1), so a file with N top-level
/// functions does not rebuild an N-entry table for each body (issue #697).
#[derive(Debug)]
struct FunctionLookupFrame {
    bindings: Bindings,
    parameters: FxSet<String>,
    /// Exact literal bindings in this frame. A possible callable without an
    /// exact identity blocks searching more distant frames for a contract.
    definitions: PersistentMap<String, Span>,
    parent: Option<Arc<FunctionLookupFrame>>,
}

impl FunctionLookupFrame {
    /// Whether a binding whose semantic name is `name` may hold a function.
    fn possible_function(&self, name: &str) -> bool {
        let possible = |raw: &str| {
            self.bindings
                .get(raw)
                .is_some_and(|ty| self.parameters.contains(raw) || ty.mode.may_be_function())
        };
        if infer::semantic_argument_name(name) == name && possible(name) {
            return true;
        }
        let mut quoted = String::with_capacity(name.len() + 2);
        ['`', '"', '\''].into_iter().any(|quote| {
            quoted.clear();
            quoted.push(quote);
            quoted.push_str(name);
            quoted.push(quote);
            possible(&quoted)
        })
    }
}

/// Inference context for one `[` subscript argument: the receiver's
/// inferred type and the argument's effective `[.data.table` role. The
/// scope carries it only while subscript arguments are being inferred,
/// so the unary-operator diagnostics can recognize data.table select
/// forms (`dt[, -c("col")]` column drops, `dt[!"key"]` key exclusion,
/// `dt[!list()]` not-join) instead of reporting base-R operand errors
/// there (issue #367).
#[derive(Debug, Clone)]
pub(crate) struct SelectSubscript {
    /// Type of the `[` receiver.
    pub(crate) receiver: RType,
    /// Effective `[.data.table` role of the subscript argument being
    /// inferred.
    pub(crate) role: SelectSlotRole,
}

/// The `[.data.table` argument role a subscript argument plays, resolved
/// from the argument's name when given and from its positional slot
/// otherwise (0 = `i`, 1 = `j`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectSlotRole {
    /// Row-filter (`i`) argument: `!` is key exclusion / not-join.
    I,
    /// Column-selector (`j`) argument: `-` and `!` are column drops.
    J,
    /// `.SDcols` argument: `-` and `!` invert the column selection.
    Sdcols,
    /// Any other argument (`by`, `drop`, `on`, ...): negated character
    /// values have no data.table select meaning there.
    Other,
}

impl SelectSlotRole {
    /// Resolve the effective role for the argument at `slot`, honoring an
    /// explicit `i =` / `j =` / `.SDcols =` tag over the positional slot.
    /// A named argument that is not one of the selector formals can never
    /// be a selector, however early it appears: `dt[, drop = -c("a")]`
    /// passes `drop` (unused by data.table), not a column drop.
    pub(crate) fn resolve(slot: usize, name: Option<&str>) -> Self {
        match name {
            Some("i") => Self::I,
            Some("j") => Self::J,
            Some(".SDcols") => Self::Sdcols,
            Some(_) => Self::Other,
            None => match slot {
                0 => Self::I,
                1 => Self::J,
                _ => Self::Other,
            },
        }
    }
}

/// Name resolution inside a data mask (a dplyr-style verb argument or a
/// table `[` call). Every scope cloned from the masked one, including
/// function bodies defined there, still evaluates inside the mask.
#[derive(Debug, Clone)]
pub(crate) struct DataMaskFrame {
    /// Which mask entry this is. Copy-on-write keeps it, so a `return()`
    /// can tell a function defined in this mask from a later mask walk.
    /// Equality ignores it.
    pub(crate) id: u64,
    /// A bare value-position symbol is a column candidate before it is a
    /// scope function, because the schema cannot prove the name absent.
    pub(crate) columns_first: bool,
    /// Names overlaid as columns by this mask or an enclosing one.
    pub(crate) columns: FxSet<String>,
    /// The lexical bindings when the mask was entered. `.env$x` and
    /// `{{ x }}` bypass column shadowing and resolve here.
    pub(crate) env: Bindings,
    /// An unknown effect inside the mask may have rebound the enclosing
    /// environment, so `env` keeps its names but not their types.
    pub(crate) env_unknown: bool,
}

impl DataMaskFrame {
    pub(crate) fn next_id() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
}

impl PartialEq for DataMaskFrame {
    fn eq(&self, other: &Self) -> bool {
        self.columns_first == other.columns_first
            && self.columns == other.columns
            && self.env == other.env
            && self.env_unknown == other.env_unknown
    }
}

/// What unmodeled code on some path into the current point may have done.
/// A path joining another keeps the union of both paths' uncertainty.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Uncertainty {
    /// An unknown effect may install delayed bindings or change syntax itself.
    /// Later literal assignments cannot prove that those effects disappeared.
    pub(crate) ops_environment: bool,
    /// An unmodeled call may force promises that mutate this frame or install
    /// active bindings. Later expression inference cannot reuse caller facts.
    pub(crate) effects: bool,
    /// A call may have replaced a binding with an active binding or promise.
    /// A later read need not return the value an assertion just checked.
    pub(crate) dynamic_bindings: bool,
    pub(crate) literal_values: bool,
    /// A call no allowlist proves inert ran in this frame, or this walk
    /// models code that may run after later statements of its frame. Either
    /// may have rebound a name unseen, so a call site's exact lexical binding
    /// no longer proves which definition it reaches. Only a function body
    /// walk starts without it.
    pub(crate) unseen_rebinds: bool,
    /// Raw escaped slot names were supplied directly to a scope. This records
    /// possible masks, never absence of dynamically created bindings.
    pub(crate) escaped_slot_names: bool,
}

impl Uncertainty {
    /// What an `if` arm passes to the continuation. A diverging arm's
    /// replaced bindings cannot be read there; its effects stay sticky.
    pub(crate) fn continuing(mut self, diverges: bool) -> Self {
        self.dynamic_bindings &= !diverges;
        self
    }
}

impl std::ops::BitOr for Uncertainty {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self {
            ops_environment: self.ops_environment || other.ops_environment,
            effects: self.effects || other.effects,
            dynamic_bindings: self.dynamic_bindings || other.dynamic_bindings,
            literal_values: self.literal_values || other.literal_values,
            unseen_rebinds: self.unseen_rebinds || other.unseen_rebinds,
            escaped_slot_names: self.escaped_slot_names || other.escaped_slot_names,
        }
    }
}

impl std::ops::BitOrAssign for Uncertainty {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

/// A single scope's binding table.
#[derive(Debug, Default, Clone)]
pub struct Scope {
    // Enclosing-frame evidence survives assignments in the current frame.
    outward_functions: Option<Arc<FunctionLookupFrame>>,
    pub(crate) uncertainty: Uncertainty,
    journal: scope_journal::Journal,
    /// Active loop in this execution frame; independent function scopes clear it.
    pub(crate) loop_frame: Option<usize>,
    /// Closed class-only vector construction, lost on writes and control-flow merges.
    pub(crate) plain_ops_vectors: FxSet<String>,
    pub(crate) known_strings: FxMap<String, Arc<str>>,
    /// Locals bound to a guard predicate (`has_x <- !is.null(x)`), keyed by
    /// the local. See `Scope::set_condition_alias`.
    pub(crate) condition_aliases: FxMap<String, Arc<literal_values::ConditionAlias>>,
    pub(crate) literal_functions: FxMap<String, Arc<infer::ops_chooser::LiteralFunction>>,
    pub(crate) reference_provenance: Option<Box<reference_facts::ScopeProvenance>>,
    pub bindings: Bindings,
    /// Names whose current binding was installed by flow narrowing rather
    /// than by an R assignment. `insert` clears this marker, so branch merging
    /// can distinguish a temporary refinement from a rebinding.
    pub(crate) narrowed_bindings: FxSet<String>,
    /// Bindings that still refer directly to function parameters. Assigning
    /// to the name clears this marker; flow narrowing preserves it.
    pub parameter_bindings: FxSet<String>,
    /// Current bindings whose successful assertion established that the value
    /// is NULL or has length one. This is narrower than changing RType's
    /// length: the NULL alternative must remain visible to other rules.
    pub(crate) scalar_asserted_bindings: FxSet<String>,
    /// A path into the current loop carries an unclassed vector of proven
    /// length greater than one. This existential fact survives type joins
    /// that collapse a vector/scalar alternative to unknown length.
    pub(crate) loop_vector_bindings: FxSet<String>,
    /// Bindings derived from list-valued expressions even when later subset
    /// inference loses the concrete mode. Used by container-shape rules.
    pub list_origin_bindings: FxSet<String>,
    /// Bindings whose current type came from a function parameter default.
    /// A default is one call shape, not a complete declaration of the
    /// parameter's runtime type, so an explicit `is.*()` guard may replace
    /// an otherwise incompatible default-derived type in its true branch.
    pub default_parameter_bindings: FxSet<String>,
    /// Bare-identifier function aliases, keyed by the local binding name.
    /// The value is the ultimate semantic callee name used by call inference.
    pub function_aliases: FxMap<String, String>,
    /// Module/package objects introduced by a lexical `box::use()` call.
    /// The binding journal restores these with the value on branch exit.
    pub(crate) box_objects: FxMap<String, box_imports::BoxObject>,
    /// Function literals defined in a nested lexical environment. These must
    /// not be resolved through the project-wide, name-only function table.
    pub(crate) lexical_functions: FxSet<String>,
    /// Exact source identity for a directly bound nested function. A name
    /// alone cannot select among same-spelled functions in different frames.
    pub(crate) lexical_definitions: PersistentMap<String, Span>,
    /// Names a block whose evaluating verb is unproven (`local()`,
    /// `test_that()`) may have written into this frame. Such a binding is
    /// only possible, so a call head of that name keeps its stub (#722).
    /// Monotone: a stale entry only restores the stub fallback.
    pub(crate) possible_block_writes: FxSet<String>,
    /// Literal packages whose `base::requireNamespace(pkg)`
    /// returned `FALSE` on the branch dominating this point (RY123). A
    /// branch-local fact: journal snapshots restore it, unknown calls and
    /// fresh execution frames clear it.
    pub(crate) failed_namespaces: FxSet<String>,
    pub data_mask_unknown: bool,
    pub(crate) data_mask: Option<Arc<DataMaskFrame>>,
    pub(crate) tidy_injection: Option<InjectionMode>,
    /// The `[` subscript argument currently being inferred, if any.
    /// See [`SelectSubscript`].
    pub(crate) select_subscript: Option<SelectSubscript>,
    pub search_path_unknown: bool,
    /// Attached or imported package uses a partial typeshed stub without an
    /// installed export inventory: unlisted names stay open (#926) without
    /// treating the partial import itself as unknown binding effects (#945).
    pub(crate) partial_stub_open: bool,
    /// Execution cannot continue in this block because a preceding operation
    /// is known to throw. Cloned scopes keep this fact local to that path.
    pub(crate) unreachable: bool,
}

/// The frame a `return()` leaves. A data mask without a column schema shares
/// its caller's lookup frame, so the mask is part of the identity: every mask
/// gets its own `DataMaskFrame` id, while a function body defined inside one
/// inherits it.
#[derive(Clone)]
pub(crate) struct ExitFrame(Option<Arc<FunctionLookupFrame>>, Option<u64>);

impl ExitFrame {
    pub(crate) fn of(scope: &Scope) -> Self {
        Self(
            scope.outward_functions.clone(),
            scope.data_mask.as_ref().map(|mask| mask.id),
        )
    }

    pub(crate) fn same(&self, scope: &Scope) -> bool {
        self.0.as_ref().map(Arc::as_ptr) == scope.outward_functions.as_ref().map(Arc::as_ptr)
            && self.1 == scope.data_mask.as_ref().map(|mask| mask.id)
    }
}

impl Scope {
    /// Start a function, deferred expression, or speculative walk without
    /// inheriting transfers from the caller's active loop.
    pub(crate) fn independent_execution_scope(&self) -> Self {
        let mut scope = self.clone();
        scope.loop_frame = None;
        // Code here may run after the caller's binding changes, so it gets
        // no scalar facts; it may prove its own.
        scope.uncertainty.dynamic_bindings = false;
        scope.uncertainty.unseen_rebinds = true;
        scope.scalar_asserted_bindings.clear();
        // A closure may run after the namespace loads, so a failed-load
        // branch fact from the defining frame proves nothing inside it.
        scope.failed_namespaces.clear();
        scope.loop_vector_bindings.clear();
        scope.known_strings.clear();
        scope.condition_aliases.clear();
        scope.unreachable = false;
        // The new frame's code is never the syntactic operand of the
        // caller's in-flight `[` argument, so data.table select forms
        // (issue #367) do not apply inside it — neither for function
        // bodies nor for deferred bodies reached through the foreach or
        // dplyr-mask walks.
        scope.select_subscript = None;
        scope
    }

    /// Enter a fresh execution frame while retaining outward call-head evidence.
    pub(crate) fn function_execution_scope(&self) -> Self {
        let mut scope = self.independent_execution_scope();
        scope.outward_functions = Some(Arc::new(FunctionLookupFrame {
            bindings: self.bindings.clone(),
            parameters: self.parameter_bindings.clone(),
            definitions: self.lexical_definitions.clone(),
            parent: self.outward_functions.clone(),
        }));
        scope
    }

    /// Whether this is the file's own frame. Every child frame -- a function
    /// body, or a block a callee evaluates in a fresh environment (`local()`,
    /// testthat blocks, injected `R6Class()` members) -- is entered through
    /// `function_execution_scope`, which records the outward frame. Speculative
    /// same-frame walks via `independent_execution_scope` clone the parent and
    /// intentionally keep the caller's frame identity.
    pub(crate) fn is_file_frame(&self) -> bool {
        self.outward_functions.is_none()
    }

    pub(crate) fn has_possible_outward_function(&self, name: &str) -> bool {
        let name = infer::semantic_argument_name(name);
        let mut frame = self.outward_functions.as_deref();
        while let Some(current) = frame {
            if current.possible_function(name) {
                return true;
            }
            frame = current.parent.as_deref();
        }
        false
    }

    /// `None`: no enclosing candidate; `Some(None)`: an enclosing candidate
    /// whose identity is unknown; `Some(Some(span))`: an exact literal in the
    /// nearest candidate frame. A nonfunction local is skipped by R's
    /// function-position lookup before this search begins.
    pub(crate) fn outward_function_definition(&self, name: &str) -> Option<Option<Span>> {
        let name = infer::semantic_argument_name(name);
        let mut frame = self.outward_functions.as_deref();
        while let Some(current) = frame {
            if current.possible_function(name) {
                return Some(current.definitions.get(name).copied());
            }
            frame = current.parent.as_deref();
        }
        None
    }

    /// Unknown code may mutate values or install active bindings. Keep names,
    /// but make value uncertainty persist across writes.
    pub(crate) fn invalidate_unknown_effects(&mut self) {
        self.clear_known_strings();
        self.clear_condition_aliases();
        if self.journal.depth > 0 {
            let names: HashSet<_> = self
                .bindings
                .keys()
                .chain(self.narrowed_bindings.iter())
                .chain(self.parameter_bindings.iter())
                .chain(self.scalar_asserted_bindings.iter())
                .chain(self.loop_vector_bindings.iter())
                .chain(self.default_parameter_bindings.iter())
                .chain(self.list_origin_bindings.iter())
                .chain(self.lexical_functions.iter())
                .chain(self.lexical_definitions.keys())
                .chain(self.function_aliases.keys())
                .chain(self.box_objects.keys())
                .cloned()
                .collect();
            for name in names {
                self.journal_binding(&name);
            }
        }
        self.failed_namespaces.clear();
        self.clear_reference_bindings();
        for (_, ty) in self.bindings.iter_mut() {
            *ty = RType::unknown();
        }
        self.narrowed_bindings.clear();
        self.parameter_bindings.clear();
        self.scalar_asserted_bindings.clear();
        self.loop_vector_bindings.clear();
        self.list_origin_bindings.clear();
        self.default_parameter_bindings.clear();
        self.function_aliases.clear();
        self.keep_box_calls_after_writes();
        self.lexical_functions.clear();
        self.lexical_definitions.clear();
        if let Some(provenance) = self.reference_provenance.as_mut() {
            provenance.invalidate_all();
        }
        self.uncertainty.effects = true;
        self.data_mask_unknown = true;
        self.invalidate_data_mask_env();
        self.search_path_unknown = true;
        self.invalidate_ops_environment();
    }

    pub(crate) fn data_mask_env_unknown(&self) -> bool {
        self.data_mask
            .as_ref()
            .is_some_and(|frame| frame.env_unknown)
    }

    /// Unknown types are absorbing, so a path that lost the mask's
    /// environment types keeps them lost through every later join.
    pub(crate) fn invalidate_data_mask_env(&mut self) {
        if let Some(frame) = self.data_mask.as_mut()
            && !frame.env_unknown
        {
            Arc::make_mut(frame).env_unknown = true;
        }
    }

    /// Whether the mask shadows a lexical binding that existed when the
    /// mask was entered and was not overlaid as a column since.
    pub(crate) fn data_mask_shadows_entry_binding(&self, name: &str) -> bool {
        self.data_mask
            .as_ref()
            .is_some_and(|frame| frame.env.contains_key(name) && !frame.columns.contains(name))
    }

    pub(crate) fn mark_data_mask_column(&mut self, name: &str) {
        if let Some(frame) = self.data_mask.as_mut() {
            Arc::make_mut(frame).columns.insert(name.to_string());
        }
    }

    pub(crate) fn data_mask_columns_first(&self) -> bool {
        self.data_mask
            .as_ref()
            .is_some_and(|frame| frame.columns_first)
    }

    /// `.env$name` inside a data mask: `None` when the name was unbound
    /// when the mask was entered.
    pub(crate) fn data_mask_env_binding(&self, name: &str) -> Option<RType> {
        let frame = self.data_mask.as_ref()?;
        let ty = frame.env.get(name)?;
        Some(if frame.env_unknown {
            RType::unknown()
        } else {
            ty.clone()
        })
    }

    pub(crate) fn invalidate_ops_environment(&mut self) {
        self.clear_known_strings();
        self.clear_ops_facts();
        self.uncertainty.ops_environment = true;
    }

    pub fn get(&self, name: &str) -> Option<&RType> {
        self.bindings.get(name)
    }

    pub fn insert(&mut self, name: impl Into<String>, t: RType) {
        let name = name.into();
        if self.box_call_after_write(&name, &t) {
            self.insert_value(name.clone(), t);
            self.set_box_object(name, box_imports::BoxObject::OpaqueCall);
        } else {
            self.insert_value(name, t);
        }
    }

    fn insert_value(&mut self, name: String, t: RType) {
        self.clear_known_string(&name);
        let written = semantic_argument_name(&name);
        self.retain_condition_aliases(|read| read != written);
        if !self.uncertainty.escaped_slot_names {
            self.uncertainty.escaped_slot_names =
                infer::custom_operator::escaped_name_may_mask_slot(&name);
        }
        if self.journal.depth > 0 {
            self.insert_with_assignment_undo(name, t);
            return;
        }
        // Empty tables may retain capacity; avoid hashing absent names.
        self.clear_ops_binding(&name);
        if let Some(provenance) = self.reference_provenance.as_mut()
            && !provenance.bindings.is_empty()
        {
            provenance.invalidate(&name);
        }

        if !self.function_aliases.is_empty() {
            self.function_aliases.remove(&name);
        }
        if !self.box_objects.is_empty() {
            self.box_objects.remove(&name);
        }
        if !self.lexical_functions.is_empty() {
            self.lexical_functions.remove(&name);
        }
        self.lexical_definitions.remove(&name);
        if !self.list_origin_bindings.is_empty() {
            self.list_origin_bindings.remove(&name);
        }
        if !self.parameter_bindings.is_empty() {
            self.parameter_bindings.remove(&name);
        }
        if !self.scalar_asserted_bindings.is_empty() {
            self.scalar_asserted_bindings.remove(&name);
        }
        if !self.loop_vector_bindings.is_empty() {
            self.loop_vector_bindings.remove(&name);
        }
        if !self.default_parameter_bindings.is_empty() {
            self.default_parameter_bindings.remove(&name);
        }
        if !self.narrowed_bindings.is_empty() {
            self.narrowed_bindings.remove(&name);
        }
        self.bindings.insert(name, t);
    }

    pub(crate) fn insert_narrowed(&mut self, name: impl Into<String>, t: RType) {
        // Preserve parameter, default-parameter, and list-origin markers;
        // clear function aliases and lexical-function markers, then mark narrowed.
        let name = name.into();
        let excludes_unclassed_vector =
            t.class.has_known_class() || matches!(t.length, Length::Zero | Length::One);
        if !self.uncertainty.escaped_slot_names {
            self.uncertainty.escaped_slot_names =
                infer::custom_operator::escaped_name_may_mask_slot(&name);
        }
        let journal = self.begin_binding_change(&name);
        self.clear_ops_binding(&name);
        if let Some(provenance) = self.reference_provenance.as_mut() {
            provenance.invalidate(&name);
        }
        self.function_aliases.remove(&name);
        self.replace_box_call_after_write(&name, &t);
        self.lexical_functions.remove(&name);
        if excludes_unclassed_vector {
            self.loop_vector_bindings.remove(&name);
        }
        self.lexical_definitions.remove(&name);
        let previous = self.bindings.insert(name.clone(), t);
        self.finish_binding_change(journal, previous);
        self.narrowed_bindings.insert(name);
    }

    pub(crate) fn insert_parameter(&mut self, name: impl Into<String>, t: RType) {
        let name = name.into();
        self.insert(name.clone(), t);
        self.journal_marker(&name, scope_journal::MarkerKind::Parameter);
        self.parameter_bindings.insert(name);
    }

    pub(crate) fn insert_parameter_default(&mut self, name: impl Into<String>, t: RType) {
        // Preserve lexical-function and list-origin markers; clear function
        // aliases and narrowing, then set both parameter markers.
        let name = name.into();
        if !self.uncertainty.escaped_slot_names {
            self.uncertainty.escaped_slot_names =
                infer::custom_operator::escaped_name_may_mask_slot(&name);
        }
        let journal = self.begin_binding_change(&name);
        self.clear_ops_binding(&name);
        if let Some(provenance) = self.reference_provenance.as_mut() {
            provenance.invalidate(&name);
        }
        self.function_aliases.remove(&name);
        self.replace_box_call_after_write(&name, &t);
        self.narrowed_bindings.remove(&name);
        self.scalar_asserted_bindings.remove(&name);
        self.loop_vector_bindings.remove(&name);
        // A parameter default may install a different function value even
        // when the lexical-callable marker is deliberately retained.
        self.lexical_definitions.remove(&name);
        let previous = self.bindings.insert(name.clone(), t);
        self.finish_binding_change(journal, previous);
        self.parameter_bindings.insert(name.clone());
        self.default_parameter_bindings.insert(name);
    }

    pub(crate) fn mark_list_origin(&mut self, name: impl Into<String>) {
        let name = name.into();
        self.journal_marker(&name, scope_journal::MarkerKind::ListOrigin);
        self.list_origin_bindings.insert(name);
    }

    pub(crate) fn has_list_origin(&self, name: &str) -> bool {
        self.list_origin_bindings.contains(name)
    }

    pub(crate) fn is_parameter(&self, name: &str) -> bool {
        self.parameter_bindings.contains(name)
    }

    pub(crate) fn mark_scalar_asserted(&mut self, name: &str) {
        if !self.scalar_asserted_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::ScalarAsserted);
            self.scalar_asserted_bindings.insert(name.to_string());
        }
    }

    /// A scalar fact counts only while no call may have swapped bindings.
    pub(crate) fn is_scalar_asserted(&self, name: &str) -> bool {
        !self.uncertainty.dynamic_bindings && self.scalar_asserted_bindings.contains(name)
    }

    pub(crate) fn clear_scalar_asserted(&mut self, name: &str) {
        if self.scalar_asserted_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::ScalarAsserted);
            self.scalar_asserted_bindings.remove(name);
        }
    }

    /// A call may have swapped a binding for an active binding or promise.
    /// Drop current scalar facts, and refuse new ones in this frame: a later
    /// assertion could read a value that the next read no longer returns.
    pub(crate) fn invalidate_scalar_assertions(&mut self) {
        self.uncertainty.dynamic_bindings = true;
        self.clear_scalar_assertions();
    }

    /// Drop current scalar facts while still allowing later assertions.
    pub(crate) fn clear_scalar_assertions(&mut self) {
        self.retain_scalar_assertions(|_| false);
    }

    /// Keep only the scalar facts `keep` accepts, journaling each removal.
    pub(crate) fn retain_scalar_assertions(&mut self, keep: impl Fn(&str) -> bool) {
        if self.scalar_asserted_bindings.is_empty() {
            return;
        }
        let lost: Vec<_> = self
            .scalar_asserted_bindings
            .iter()
            .filter(|name| !keep(name))
            .cloned()
            .collect();
        for binding in lost {
            self.clear_scalar_asserted(&binding);
        }
    }

    pub(crate) fn mark_loop_vector(&mut self, name: &str) {
        if !self.loop_vector_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::LoopVector);
            self.loop_vector_bindings.insert(name.to_string());
        }
    }

    pub(crate) fn clear_loop_vector(&mut self, name: &str) {
        if self.loop_vector_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::LoopVector);
            self.loop_vector_bindings.remove(name);
        }
    }

    pub(crate) fn is_default_parameter(&self, name: &str) -> bool {
        self.default_parameter_bindings.contains(name)
    }

    pub(crate) fn set_function_alias(&mut self, name: impl Into<String>, target: String) {
        let name = name.into();
        self.journal_alias(&name);
        self.function_aliases.insert(name, target);
    }

    pub(crate) fn set_box_object(
        &mut self,
        name: impl Into<String>,
        object: box_imports::BoxObject,
    ) {
        let name = name.into();
        self.journal_binding(&name);
        self.box_objects.insert(name, object);
    }

    pub(crate) fn mark_lexical_function(&mut self, name: impl Into<String>, definition: Span) {
        let name = name.into();
        self.mark_lexical_callable(name.clone());
        self.mark_bound_function_definition(name, definition);
    }

    /// Keep the exact source identity of a direct literal binding without
    /// changing ordinary top-level function resolution through the table.
    pub(crate) fn mark_bound_function_definition(
        &mut self,
        name: impl Into<String>,
        definition: Span,
    ) {
        let name = name.into();
        self.journal_lexical_definition(&name);
        self.lexical_definitions.insert(name, definition);
    }

    /// Retain lexical shadowing after a join even when its exact source
    /// definition is no longer common to every reachable path.
    pub(crate) fn mark_lexical_callable(&mut self, name: impl Into<String>) {
        let name = name.into();
        self.journal_marker(&name, scope_journal::MarkerKind::Lexical);
        self.lexical_functions.insert(name);
    }

    pub(crate) fn is_lexical_function(&self, name: &str) -> bool {
        self.lexical_functions.contains(name)
    }

    /// Whether this frame's binding of the bare call head `name` may be the
    /// function R calls, hiding a same-named stub: R's call lookup stops at a
    /// function or opaque value, or a union with a closure member (#700),
    /// and skips any other value. A write that may have escaped an unproven
    /// `local()`/`test_that()` block is only a possible binding (#722).
    pub(crate) fn binding_may_be_callee(&self, name: &str) -> bool {
        !self.possible_block_writes.contains(name)
            && self.get(name).is_some_and(|binding| {
                binding.mode == Mode::Function
                    || binding.mode.is_unknown()
                    || binding.members.as_ref().is_some_and(|members| {
                        members.iter().any(|member| member.mode == Mode::Function)
                    })
            })
    }

    pub(crate) fn lexical_definition(&self, name: &str) -> Option<Span> {
        self.lexical_definitions.get(name).copied()
    }

    pub(crate) fn forget_lexical_definition(&mut self, name: &str) {
        self.journal_lexical_definition(name);
        self.lexical_definitions.remove(name);
    }

    pub(crate) fn function_alias(&self, name: &str) -> Option<&str> {
        self.function_aliases.get(name).map(String::as_str)
    }

    pub fn with_unknown_data_mask(mut self) -> Self {
        self.data_mask_unknown = true;
        self
    }

    pub fn mark_search_path_unknown(&mut self) {
        self.search_path_unknown = true;
    }

    pub fn mark_partial_stub_open(&mut self) {
        self.partial_stub_open = true;
    }

    /// Whether unlisted bindings may come from an unknown search path or a
    /// partial package stub.
    pub(crate) fn has_open_search_path(&self) -> bool {
        self.search_path_unknown || self.partial_stub_open
    }
}

/// Which lexical scope a [`ScopeRecord`] snapshot came from.
///
/// R has exactly two lexical scope kinds: the top level of a source file
/// and function bodies. Braced blocks, `if` branches, and loop bodies all
/// assign into the enclosing function's environment, so no other kinds
/// exist to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeRecordKind {
    Top,
    Function,
}

/// One lexical scope's binding table, snapshotted when the checker's
/// diagnostic walk finishes that scope's body.
///
/// The snapshot is the FINAL state of the table (after the body's last
/// statement), matching what a reader at the closing brace would observe;
/// consumers that need "in scope at line N" semantics can use each
/// binding's definition position, which the dump layer derives from the
/// AST. Only the pass-3 (diagnostic-emitting) walk records scopes: the
/// fixpoint and signature-building walks reuse the same walker but run
/// in discarding mode, so no scope is captured twice.
#[derive(Debug, Clone)]
pub struct ScopeRecord {
    pub kind: ScopeRecordKind,
    /// The bound name for `f <- function(...)` definitions; `None` for
    /// anonymous statement-position literals and the top level.
    pub name: Option<String>,
    /// Span of the function literal; the whole file for the top level.
    pub span: Span,
    /// `(name, span)` for every formal parameter. Parameters are also
    /// present in `scope.bindings` (marked in `parameter_bindings`), but
    /// the source spans live only here because `Scope` is a plain
    /// name-to-type table.
    pub params: Vec<(String, Span)>,
    /// The final binding table of the scope.
    pub scope: Scope,
}

/// A user-defined function recorded for interprocedural inference.
/// We store the AST nodes by index into a side-table the checker owns,
/// avoiding lifetime entanglement with the SourceFile.
#[derive(Debug, Clone)]
pub(crate) struct UserFn {
    pub(crate) params: Vec<UserParam>,
    /// The source formals, for the effect summary of an invoked helper.
    pub(crate) source_params: Arc<[Param]>,
    /// Definition identity, independent of a same-spelled binding elsewhere.
    pub(crate) source_path: String,
    pub(crate) source_package: Option<String>,
    pub(crate) definition_span: Span,
    /// Physical source identity for relative imports in functions defined
    /// by an on-disk file whose diagnostic path may be lossy.
    pub(crate) source_native_path: Option<PathBuf>,
    // The function body, shared via `Arc` so the per-fixpoint-iteration
    // clone in `refine_fn_return` is a cheap refcount bump rather than a
    // deep clone of every statement. The body is immutable after
    // `record_fn`, so sharing is safe. `Arc` (not `Rc`) so the
    // `FnTable` stays `Send` -- the LSP moves it across async tasks.
    pub(crate) body: Arc<[Stmt]>,
    /// Writes outside this function's frame. Shared clones compute the
    /// summary only if an opted-in declaration call needs it.
    outward_writes: Arc<OnceLock<collect::WriteSet>>,
    /// What a call learns from a one-operation body (#646).
    pub(crate) contract: Option<infer::CallContract>,
    // Currently-inferred return type. Starts as UNKNOWN, refined by
    // each fixpoint iteration. Stored as a slot index so all calls
    // observe the latest refinement without rebuilding the table.
    pub(crate) return_slot: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UserParam {
    pub(crate) name: String,
    pub(crate) type_: RType,
    pub(crate) required: bool,
    pub(crate) defaulted: bool,
    pub(crate) defused: bool,
    /// Sibling formals whose default forces this defused argument first: a
    /// call that omits one evaluates the actual (#790).
    pub(crate) forcing_defaults: Vec<String>,
    /// Whether the function captures this argument as an unevaluated
    /// expression (for example through `substitute(x)`).
    pub(crate) quoting: bool,
    /// Whether no evaluation of the body can force this argument, so a
    /// call to this exact definition never evaluates the actual.
    pub(crate) unforced: bool,
    /// Whether the body and defaults use this argument only through
    /// `missing()` or promise capture, as a `check_not_missing(x)` validator
    /// does, so a call never forces the actual.
    pub(crate) missing_only: bool,
    pub(crate) injection: Option<InjectionMode>,
}

/// The complete portion of a user-defined function signature that can affect
/// how a caller is analyzed. Keep this snapshot separate from return slots:
/// callers depend on argument matching and evaluation semantics even when a
/// function's inferred return type is unchanged.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CallerVisibleSignature {
    parameters: Vec<UserParam>,
    contract: Option<infer::CallContract>,
}

impl UserFn {
    pub(crate) fn outward_writes(&self) -> &collect::WriteSet {
        self.outward_writes
            .get_or_init(|| collect::function_outward_writes(&self.source_params, &self.body))
    }

    /// Same formal names, order, and requiredness: the facts RY090/RY091
    /// read from a definition.
    fn formals_agree(&self, other: &UserFn) -> bool {
        self.params.len() == other.params.len()
            && self
                .params
                .iter()
                .zip(&other.params)
                .all(|(left, right)| left.name == right.name && left.required == right.required)
    }

    pub(crate) fn caller_visible_signature(&self) -> CallerVisibleSignature {
        CallerVisibleSignature {
            parameters: self.params.clone(),
            contract: self.contract,
        }
    }

    /// Returns whether the seed wrote any parameter metadata.
    fn seed_caller_visible_signature(&mut self, signature: &CallerVisibleSignature) -> bool {
        // A function outside the incremental fixpoint scope has an unchanged
        // definition. Still guard the identity shape so a bad scope can never
        // copy metadata onto different formals.
        if self.params.len() != signature.parameters.len()
            || self
                .params
                .iter()
                .zip(&signature.parameters)
                .any(|(current, previous)| current.name != previous.name)
        {
            return false;
        }
        for (current, previous) in self.params.iter_mut().zip(&signature.parameters) {
            *current = previous.clone();
        }
        true
    }
}

/// Side-table of inferred return types, indexed by `UserFn::return_slot`.
/// Stored separately so we can clone the table cheaply when entering a
/// nested inference pass without deep-cloning the function bodies.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReturnSlots(pub(crate) Vec<RType>);

impl ReturnSlots {
    fn get(&self, i: usize) -> RType {
        self.0.get(i).cloned().unwrap_or(RType::unknown())
    }
    fn set(&mut self, i: usize, t: RType) {
        if i >= self.0.len() {
            self.0.resize(i + 1, RType::unknown());
        }
        self.0[i] = t;
    }
}

/// Interprocedural facts collected from every project file. `functions`
/// owns which definition a name denotes (see `definitions`).
///
/// S3 method dispatch is modeled separately: assignments named
/// `<generic>.<class>` (e.g. `print.foo`) are also recorded in
/// `s3_methods` keyed by `(generic, class)`. The method body shares
/// `return_slots` with regular functions so the fixpoint loop refines
/// it the same way.
#[derive(Debug, Clone, Default)]
pub(crate) struct FnTable {
    pub(crate) functions: Definitions,
    /// Global-frame direct literal bindings addressable by declaration
    /// source identity. Kept by binding name for cross-file invalidation;
    /// nested local literals cannot be changed by another file's global
    /// write. Unlike a live binding, this retains earlier same-name definitions.
    pub(crate) capture_literal_bindings: FxMap<String, FxSet<(String, usize, usize)>>,
    /// A closure captures an environment, not a frozen binding value. If a
    /// later assignment in that environment can replace a literal, its
    /// captured identity cannot prove a deferred call contract.
    pub(crate) rebound_after_capture: FxSet<(String, usize, usize)>,
    /// Writes that may reach the global frame: ordinary writes there
    /// (including expressions, control tests, and `for` binders) and
    /// outward writes from any depth. Nested local writes are excluded.
    pub(crate) capture_writes: collect::WriteSet,
    /// Some file's top-level code may run code whose binding effects are
    /// unknown (any call, operator, index, or non-literal read). A deferred
    /// body then cannot prove that a captured global literal is still the
    /// binding when it runs.
    pub(crate) unproven_top_level: bool,
    // Collected once so conservative syntax checks do not rescan all functions.
    pub(crate) has_escaped_binding_names: bool,
    // Operator lookup also checks formals/nested names during source-less
    // project refinement, without broadening other syntax proof guards.
    pub(crate) has_escaped_operator_names: bool,
    pub(crate) has_escaped_slot_names: bool,
    // Some project code names a binding installer (`load`, `source`,
    // `list2env`, `eval`, ...), which may replace any binding anywhere:
    // call contracts (#646) are then off project-wide.
    pub(crate) may_install_bindings: bool,
    // `(generic, class)` -> return slot index. Mirrors the same
    // `return_slots` storage as `fns`; lookups during dispatch consult
    // this map for an S3 method before falling back to the generic.
    pub(crate) s3_methods: FxMap<(String, String), usize>,
    // Names an unconditional top-level `registerS3method()`/`.S3method()`
    // registers as S3 methods, whatever their spelling (#348).
    pub(crate) registered_s3_methods: FxSet<String>,
    // Names a global-frame literal binds where the definition collector
    // does not record it (braces, `local()`, expression position), so
    // `capture_literal_bindings` misses that definition.
    pub(crate) unrecorded_global_literals: FxSet<String>,
    // Names of all top-level variable assignments across all files in
    // the project. Used to suppress RY010 for cross-file references:
    // when an identifier is not in the current scope but IS in this
    // set, we know it's defined in another file (or later in this
    // same file) and return opaque instead of flagging it as unbound.
    pub(crate) known_vars: std::collections::HashSet<String>,
    // Names any project file's code may `<<-` into the shared top-level
    // frame (issue #706). Function bodies run after the whole namespace
    // has loaded, so they read these as unknown whatever the file order.
    pub(crate) superassigned: std::collections::HashSet<String>,
    // Names bound to callable objects that are not ordinary R functions.
    // S7 class and generic objects implement `()` themselves, so call-position
    // lookup must treat them as candidates even though their inferred value is
    // otherwise opaque.
    pub(crate) callable_vars: std::collections::HashSet<String>,
    // Syntactic call sites used only for conservative internal-helper
    // default selection, keyed by the unqualified member name.
    pub(crate) call_sites: FxMap<String, Vec<CallSite>>,
    // Calls that forward an enclosing formal directly into another
    // function. Used to propagate evidence that a caller's default can reach
    // a callee parameter without treating every callee default as exhaustive.
    forwarded_calls: Vec<ForwardedCall>,
}

/// Mark the literals a write set may rebind as no longer captured.
fn rebind_captured(
    rebound: &mut FxSet<(String, usize, usize)>,
    writes: &collect::WriteSet,
    literals: &FxMap<String, FxSet<(String, usize, usize)>>,
) {
    for (name, definitions) in literals {
        if writes.may_write(name) {
            rebound.extend(definitions.iter().cloned());
        }
    }
}

impl FnTable {
    /// The argument names of each call that can reach a project function
    /// `name` defined in `package`'s sources: `pkg::name` reaches it only
    /// when `pkg` is that package.
    pub(crate) fn project_call_sites<'a>(
        &'a self,
        name: &str,
        package: Option<&'a str>,
    ) -> impl Iterator<Item = &'a [Option<String>]> {
        self.call_sites
            .get(name)
            .into_iter()
            .flatten()
            .filter(move |site| site.package.is_none() || site.package.as_deref() == package)
            .map(|site| site.arguments.as_slice())
    }

    pub(crate) fn was_rebound_after_capture(&self, path: &str, span: Span) -> bool {
        self.rebound_after_capture
            .contains(&(path.to_string(), span.start, span.end))
    }

    /// Note a bound name for the conservative escaped-spelling guards.
    pub(crate) fn note_bound_name(&mut self, name: &str) {
        self.has_escaped_binding_names |= name.contains('\\');
        self.has_escaped_operator_names |=
            infer::custom_operator::escaped_name_may_mask_operator(name);
        self.has_escaped_slot_names |= infer::custom_operator::escaped_name_may_mask_slot(name);
    }

    fn append_collected(
        &mut self,
        collected: &FnTable,
        return_slots: &mut ReturnSlots,
        collected_slots: &ReturnSlots,
    ) {
        let slot_offset = return_slots.0.len();
        return_slots.0.extend_from_slice(&collected_slots.0);

        // Project files share a global environment, but the inventory does
        // not prove execution order. Broader syntactic writes come from the
        // scope-aware mutation scan, not `known_vars` (which deliberately
        // omits expression-position assignments and loop binders).
        rebind_captured(
            &mut self.rebound_after_capture,
            &collected.capture_writes,
            &self.capture_literal_bindings,
        );
        rebind_captured(
            &mut self.rebound_after_capture,
            &self.capture_writes,
            &collected.capture_literal_bindings,
        );

        let replaced: HashSet<_> = collected
            .functions
            .names()
            .filter(|name| self.functions.binds(name))
            .collect();
        if !replaced.is_empty() {
            self.forwarded_calls
                .retain(|call| !replaced.contains(&call.caller));
        }
        self.has_escaped_binding_names |= collected.has_escaped_binding_names;
        self.unproven_top_level |= collected.unproven_top_level;
        self.has_escaped_operator_names |= collected.has_escaped_operator_names;
        self.has_escaped_slot_names |= collected.has_escaped_slot_names;
        self.may_install_bindings |= collected.may_install_bindings;
        self.functions.append(&collected.functions, slot_offset);
        for (name, definitions) in &collected.capture_literal_bindings {
            self.capture_literal_bindings
                .entry(name.clone())
                .or_default()
                .extend(definitions.iter().cloned());
        }
        self.rebound_after_capture
            .extend(collected.rebound_after_capture.iter().cloned());
        self.capture_writes.extend(collected.capture_writes.clone());
        self.s3_methods.extend(
            collected
                .s3_methods
                .iter()
                .map(|(k, &slot)| (k.clone(), slot + slot_offset)),
        );
        self.registered_s3_methods
            .extend(collected.registered_s3_methods.iter().cloned());
        self.unrecorded_global_literals
            .extend(collected.unrecorded_global_literals.iter().cloned());
        self.known_vars.extend(collected.known_vars.iter().cloned());
        self.superassigned
            .extend(collected.superassigned.iter().cloned());
        self.callable_vars
            .extend(collected.callable_vars.iter().cloned());
        for (name, sites) in &collected.call_sites {
            self.call_sites
                .entry(name.clone())
                .or_default()
                .extend(sites.iter().cloned());
        }
        self.forwarded_calls
            .extend(collected.forwarded_calls.iter().cloned());
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CallSite {
    /// The syntactic `pkg::` or `pkg:::` qualifier, if any.
    package: Option<String>,
    /// Each argument's optional exact name.
    arguments: Vec<Option<String>>,
}

#[derive(Debug, Clone)]
struct ForwardedCall {
    caller: String,
    callee: String,
    /// Original syntactic callee name, retaining a package qualifier for
    /// typeshed resolution (`dbplyr::translate_sql`, for example).
    stub_callee: String,
    caller_params: Vec<Param>,
    arguments: Vec<(Option<String>, Option<String>)>,
    call_start: usize,
}

/// Maximum refinement rounds before retaining the current inferred types.
pub(crate) const MAX_FIXPOINT_DEPTH: usize = 8;

/// Maximum nesting depth for closure inference. Deeper closures retain
/// function mode without an inferred signature.
pub(crate) const MAX_CLOSURE_DEPTH: usize = 3;

#[derive(Clone)]
pub(crate) struct EnclosingFormals {
    pub(crate) names: FxSet<String>,
    pub(crate) has_dots: bool,
    /// Every formal has no default or a literal one, so forcing a formal
    /// cannot run code that rebinds another name in this frame.
    pub(crate) literal_defaults_only: bool,
    /// A forced default may install one of these names in this frame at
    /// runtime; a same-named outward declaration is then not certain.
    pub(crate) possible_default_writes: collect::WriteSet,
    /// The function's own span, keying [`Checker::formal_reads`] for
    /// RY111's dead-formal gate.
    pub(crate) function_span: Span,
    /// Each defaulted formal's authored default type, inferred in
    /// the default scope at body entry. Independent evidence about
    /// the no-argument call path (like `authored_default` for
    /// declarations): the binding's own type must also cover
    /// supplied arguments, so it cannot carry this. Read by the
    /// `switch` selector check (#323); empty for injected
    /// literals, whose formals were never authored here.
    pub(crate) authored_defaults: FxMap<String, RType>,
    /// Names this frame's body may write (the `frame_writes`
    /// entry pushed with it, cloned at body entry so the two
    /// stacks cannot drift apart at injected-literal frames).
    /// The switch default check scopes its write guard to the
    /// frames from the read through the formal's owner.
    pub(crate) body_writes: collect::WriteSet,
}

/// Which condition an assertion wrapper proves about its probe
/// argument (#344): an error it catches, or a warning it expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeKind {
    Error,
    Warning,
}

impl ProbeKind {
    /// Whether this assertion catches errors from its probe, so even
    /// error-severity findings inside it are the asserted behavior.
    pub(crate) fn catches_errors(self) -> bool {
        self == ProbeKind::Error
    }

    /// Whether a finding of `severity` inside this probe demotes:
    /// an error-catching probe demotes everything; a
    /// warning-assertion probe demotes only non-error findings.
    pub(crate) fn demotes(self, severity: Severity) -> bool {
        self.catches_errors() || severity != Severity::Error
    }
}

pub struct Checker {
    journal_delta_cache: scope_journal::BranchChanges,
    /// See [`infer::HeldCast`].
    pub(crate) held_cast: Option<infer::HeldCast>,
    /// Depth inside a base `tryCatch` `expr` guarded by an `error`
    /// handler: failed-namespace accesses there are deliberate probes
    /// (RY123 stays silent), including guards installed inside `expr`.
    pub(crate) caught_namespace_probe_depth: usize,
    #[cfg(test)]
    journal_branches: bool,
    pub(crate) loop_frames: Vec<infer::loops::LoopExitFrame>,
    typeshed: Arc<Typeshed>,
    user_stubs: Arc<BTreeMap<String, Typeshed>>,
    box_modules: Arc<box_imports::BoxModules>,
    box_package_cache: HashMap<(PathBuf, String), Arc<box_imports::BoxInventory>>,
    /// Identities of the modules whose loading led to this check; empty
    /// for a file checked in its own right.
    box_loading: Vec<PathBuf>,
    /// This check imported a module that was still loading, directly or
    /// through a nested module.
    box_cycle: bool,
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// Explicitly adopted structured records. Empty unless a caller opts in.
    pub(crate) declarations: Arc<declaration_check::DeclarationSet>,
    pub(crate) declaration_findings: Vec<DeclarationFinding>,
    pub(crate) path: String,
    /// Native path of the file currently being inferred or emitted. Keep
    /// diagnostics on `path`, but resolve relative box modules from this.
    pub(crate) native_path: Option<PathBuf>,
    /// Source text corresponding to `path`, set at every production check seam.
    /// Messages that quote source spelling slice this exact text by parser
    /// spans.
    pub(crate) source: String,
    escaped_operator_bindings: bool,
    escaped_slot_bindings: bool,
    /// Some external or imported name keeps an escaped (`\`) spelling.
    escaped_external_bindings: bool,
    // When true, `emit` is a no-op. Set during pass-2 (fixpoint) return-
    // type refinement and closure-signature building so the single
    // inference engine can be used for both the pure and the diagnostic
    // walk: pass 2 runs the identical `infer` with `discarding = true`,
    // pass 3 with `false`.
    discarding: bool,
    // When true, `emit` is a no-op while the walk itself is unchanged:
    // set while walking the arm a literal `if (TRUE)` / `if (FALSE)`
    // never takes (issue #703). Unlike `discarding`, it keeps reference
    // and scope capture, so navigation over dead code is unaffected.
    in_dead_arm: bool,
    // Spans of error-assertion probe arguments currently being inferred
    // (`expect_error(<probe>)`, `try(<probe>)`, ...; issue #344). A
    // diagnostic whose span lies inside one is demoted one confidence
    // tier at emit time, the same down-weight non-source paths receive
    // in post-processing. Demotion is once per diagnostic, however
    // many probes nest around its span. A warning-assertion probe
    // (`expect_warning`) demotes only non-error findings: it does not
    // catch errors, so a proven error inside it is a genuine defect.
    // Balanced by `infer_call`; empty between calls.
    assertion_probe_spans: Vec<(Span, ProbeKind)>,
    // User-defined functions collected in pass 1. Stored behind an `Arc`
    // so the multi-file `Project` can share the refined tables across
    // per-file pass-3 emitters without deep-cloning them.
    // Mutation goes through `Arc::make_mut` (a copy-on-write clone when
    // the refcount is >1); passes 1/2 own their tables uniquely, and pass
    // 3 only reads, so the COW clone never actually fires in practice.
    pub(crate) fn_table: Arc<FnTable>,
    /// Top-level bindings that may suppress RY010 for the file being
    /// emitted. Project checking installs either a package R/ pool or the
    /// current script's own bindings.
    known_vars: Arc<HashSet<String>>,
    /// `<<-` targets of a package's `R/` files, replacing
    /// `fn_table.superassigned` when the file being emitted is one of them.
    namespace_superassigned: Option<Arc<HashSet<String>>>,
    // Inferred return types, refined by the fixpoint loop. Same Arc-shared
    // story as `fn_table`.
    pub(crate) return_slots: Arc<ReturnSlots>,
    // Slot reads during one refinement, including signature-only dependencies.
    refinement_reads: std::cell::RefCell<Option<Vec<usize>>>,
    // Return slots the running fixpoint has not computed yet (bottom).
    // Empty outside the fixpoint, so diagnostics never observe bottom.
    uncomputed_returns: FxSet<usize>,
    // Optional named dependencies for the next incremental project check.
    refinement_dependencies: Option<HashMap<String, HashSet<String>>>,
    #[cfg(test)]
    refinement_counts: HashMap<String, usize>,
    // Statement blocks walked, so tests can bound the work per nesting
    // level (#893).
    #[cfg(test)]
    block_walks: usize,
    // Stack of function names currently being inferred (cycle detection).
    pub(crate) inferring: Vec<String>,
    // Closure-nesting depth of the literal whose body `walk_literal_returns`
    // is walking: 0 outside any signature walk. A literal met there is one
    // level deeper, so `MAX_CLOSURE_DEPTH` bounds nested signature and
    // callback-return inference (#893).
    closure_depth: usize,
    // Packages attached via `library(pkg)` / `require(pkg)`, plus any
    // declared in `ry.toml`'s `packages` key (threaded in via
    // `set_loaded`), each with the packages it attaches in turn. The dplyr
    // NSE verbs are gated on `dplyr` being present here,
    // so a bare `filter(df, ...)` only gets dplyr NSE treatment when
    // dplyr is in scope; otherwise it falls through to regular
    // resolution. Pass-3 emitters share the project-wide set by Arc; the
    // single-file library/require path uses copy-on-write mutation.
    pub(crate) loaded: Arc<HashSet<String>>,
    /// Packages that may supply ordinary bare names in this file.  This is
    /// deliberately narrower than `loaded`: Project keeps the latter as a
    /// union for dplyr NSE gating, while R's search path is file-local.
    pub(crate) bare_loaded: Arc<HashSet<String>>,
    // Opaque names proven to exist by metadata for the current source file.
    // Kept separate from the project-wide FnTable so imports from one R
    // package cannot suppress RY010 in an unrelated package checked in the
    // same invocation.
    external_bindings: HashSet<String>,
    pub(crate) package_facts: ry_workspace::PackageFacts,
    /// The package whose `R/` code is being walked: the emitted file's, or
    /// during refinement the definition's. Its bare calls select only that
    /// package's definitions; tests and scripts (`None`) select from the
    /// whole project.
    namespace: Option<String>,
    imported_from: HashMap<String, String>,
    external_s3_methods: HashSet<(String, String)>,
    external_s3_method_functions: HashMap<(String, String), String>,
    /// Method screens derived from the collected and imported tables. They
    /// cannot change during inference; collection and the setters reset it.
    method_screens: std::sync::OnceLock<infer::binop::MethodScreens>,
    load_bindings: HashMap<usize, HashSet<String>>,
    // Names assigned anywhere in enclosing function bodies. They are added
    // only when checking a nested closure, matching R's deferred lexical
    // capture without making a direct read-before-assignment valid. The
    // current body's set also models expressions deferred by `on.exit()`.
    deferred_captures: Vec<HashSet<String>>,
    // Per enclosing body (the file, then each function body): the `<<-`
    // targets its code may write, collected before the body is walked
    // (issue #706). A closure body runs when called, possibly after a
    // writer defined later in the source, so it starts with the innermost
    // set unknown-typed.
    superassigned_captures: Vec<HashSet<String>>,
    // Lexical function context used by call-site rules such as RY096.
    // A stack is required because nested functions replace, rather than
    // inherit, the set of formals relevant to `hasArg()`.
    enclosing_formals: Vec<EnclosingFormals>,
    // Per enclosing function frame, from before its defaults run: names its
    // own code (body or defaults) may bind at any time.
    frame_writes: Vec<collect::WriteSet>,
    // Values already inferred before a pipe is desugared into a call. This
    // cache is populated only for the duration of that rewritten call, so it
    // never crosses a scope-changing inference boundary.
    pipe_argument_types: HashMap<Span, RType>,
    /// Whether the pipe chain rooted at a span starts at magrittr's `.`.
    /// The AST is immutable during a check, so this is safe to cache and
    /// keeps a long pipeline from re-walking its whole left spine at every
    /// stage (#842).
    leading_dot_chains: HashMap<Span, bool>,
    // True while inferring the LHS of a leading-dot magrittr chain
    // (`. %>% f`), so the recursive inner pipe walk treats the already
    // bound `.` as data instead of re-entering the lambda arm.
    in_leading_dot_chain: bool,
    /// Span of the expression currently being coerced to a scalar logical
    /// value by `if`, `&&`, or `||`. Call-site idiom checks use this exact
    /// span so a proven boolean operand is distinguished from a value nested
    /// inside another expression.
    boolean_context_span: Option<Span>,
    // When true, the pass-3 walk snapshots every completed lexical scope
    // into `scope_records`. Off by default so ordinary checks (and the
    // LSP) pay nothing; `dump-types` opts in. Recording is additionally
    // suppressed while `discarding`, which keeps the fixpoint and
    // signature-building walks (the same walker in discarding mode) from
    // double-capturing a body.
    capture_scopes: bool,
    capture_references: bool,
    reference_capture: Option<Box<reference_facts::ReferenceCapture>>,
    scope_records: Vec<ScopeRecord>,
    // One frame per function body walked while `capture_scopes` is set:
    // the body's execution frame and the joined states of the paths that
    // left it through `return()`. Only scope recording reads them, so
    // diagnostics cannot move.
    /// Per function body being recorded: the frame it runs in (lookup frame
    /// and data mask) and the join of its `return()` states.
    scope_exit_paths: Vec<(ExitFrame, Option<Box<Scope>>)>,
    // Assignment-site types for editor hints, captured only on request.
    assignment_types: Option<HashMap<Span, RType>>,
    // Armed vacuous-all guards (RY110), installed by the pass-3 walk at
    // `if`/`stopifnot` guard sites and consumed at stub-declared call
    // arguments on the accepted path. Cleared per check run.
    vacuous_guards: Vec<infer::vacuous::VacuousGuard>,
    // Guard-helpers (RY110, issue #479): single-formal functions the
    // checked file defines whose body is (or returns) the recognized
    // vacuous-all chain. Indexed from the file's own statements once per
    // pass-3 run (file-local, so no cross-file spans); both clear per run.
    vacuous_helpers: FxMap<String, infer::vacuous::VacuousHelper>,
    // Elementwise-validation provenance (RY110, issue #479): locals
    // bound by a `map`-family call applying a guard-helper
    // (`valid <- map_lgl(args, is_numeric_or_na)`), consumed by the
    // `if`/`stopifnot` hooks when the result is reduced with `all()`.
    // Rebinding drops the entry, like a guard rebind. Cleared per run.
    vacuous_map_results: FxMap<String, infer::vacuous::VacuousMapProvenance>,
    // For every statement, the byte range of the statements following it
    // in its enclosing list: the accepted path of a rejecting guard
    // (`if (!(G)) stop(...)`, `stopifnot(G)`). Indexed once per check run
    // by `emit_diagnostics`.
    stmt_continuations: HashMap<Span, Span>,
    // Every function literal or definition's formal names with the
    // function's span: the binding-identity shadow set RY110's demand
    // check consults, so a demand on a closure parameter does not
    // consume an enclosing function's same-named guard.
    formal_shadows: Vec<(String, Span)>,
    // RY111's dead-formal gate, indexed once per pass-3 run by
    // `emit_diagnostics`: for every function the file defines, the set
    // of its own formals that its body reads anywhere (nested closure
    // bodies included). A call site hardcoding a constant for an
    // enclosing formal fires only when NO read exists -- a body that
    // branches on, forwards, or validates the formal demonstrates the
    // caller's value is handled, making per-site constants chosen
    // child semantics rather than the shadowing mistake (the corpus
    // idioms: dbplyr's sql_render methods forward `subquery` at their
    // own wrapper, stringr's detect guards `if (ignore_case)` before
    // its fixed `regex(...)`, tibble's set_tidy_names forwards
    // `quiet = quiet` at the user-facing call).
    formal_reads: FxMap<Span, FxSet<String>>,
    // Spans of function literals that are dynamic-construction
    // placeholders: `x <- function(...)` followed, before any rebind of
    // `x`, by `formals(x) <- ...` / `body(x) <- ...` in the same lexical
    // scope (issue #380), mapped to the strongest replacement in force.
    // Indexed once per pass-3 run by `emit_diagnostics`;
    // `enter_function_body` drops the placeholder-invalidated rules
    // (RY010; RY080 only under body<-) from such a literal's internals.
    // Literals whose closure later receives `environment(x) <-` (issue
    // #716) are walked without the defining frame's bindings.
    dynamic_closure_literals: infer::dynamic_closure::DynamicClosures,
    // RY124: `enclosing_formals` lengths of the `.onLoad`/`.onAttach`
    // bodies currently being walked, so a call directly in a load hook
    // counts as load-time execution while a closure nested in the hook
    // (deferred until called) does not.
    load_hook_frames: Vec<usize>,
    // RY124: source ranges an `interactive()`/`getOption()`/`Sys.getenv()`
    // condition guards, indexed once per pass-3 run from the file's own
    // syntax (`infer::network::index_guarded_spans`).
    network_guarded_spans: Vec<Span>,
    // RY124: whether this file's top level is load-time execution,
    // computed once per pass-3 run (`infer::network::load_context_file`)
    // rather than re-derived from the path at every call.
    network_load_context_file: bool,
    // RY124: per-pass memo of wrapper-body scans, keyed by the wrapper
    // definition's span; cleared with `network_guarded_spans`.
    network_wrapper_cache: HashMap<Span, bool>,
    // RY124: depth inside lazily forced parameter defaults, where
    // evaluation at load cannot be assumed. (`delayedAssign` values
    // need no depth: `infer_local_delayed_assign_call` never walks
    // the value expression, so no diagnostic can fire inside one.)
    lazy_context_depth: usize,
}

impl Checker {
    pub fn new(path: &str) -> Self {
        Self::with_tables_impl(
            path,
            Arc::new(FnTable::default()),
            Arc::new(ReturnSlots::default()),
        )
    }

    pub fn check(&mut self, file: &SourceFile) -> &[Diagnostic] {
        // Passes 1-2 (collect + fixpoint) reset every derived table first,
        // so a second `check` on the same instance starts fresh rather
        // than accumulating the previous run's functions, known-vars, and
        // diagnostics.
        self.run_passes(file);

        // Pass 3: final walk, emitting all diagnostics. Function calls
        // now resolve against the refined FnTable.
        self.emit_diagnostics(file);
        &self.diagnostics
    }

    // Check a file and return both diagnostics and the final top-level
    // scope. This snapshot describes scope exit, not individual assignments.
    pub fn check_with_scope(&mut self, file: &SourceFile) -> (Vec<Diagnostic>, Scope) {
        self.run_passes(file);
        // Emit parse errors after the collection/refinement passes (both
        // run with emission suppressed), so RY000s lead the diagnostic
        // vector rather than being wiped or buried by it.
        let scope = self.emit_diagnostics(file);
        (std::mem::take(&mut self.diagnostics), scope)
    }

    /// The shared prologue of [`check`](Self::check) and
    /// [`check_with_scope`](Self::check_with_scope): set the source seams,
    /// clear the previous run's diagnostics and derived tables, run pass 1
    /// (collection) and pass 2 (the return-type fixpoint), and refresh
    /// `known_vars` from the refined table. Emits nothing: collection is
    /// silent by design and the fixpoint forces discarding mode.
    fn run_passes(&mut self, file: &SourceFile) {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.source.clone_from(&file.source);
        // A file checked in its own right rereads its modules; a nested
        // module shares its importer's run.
        if self.box_loading.is_empty() {
            self.box_modules.forget_inventories();
        }
        self.box_package_cache.clear();
        self.escaped_operator_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_operator(name));
        self.escaped_slot_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_slot(name));
        self.diagnostics.clear();
        // Spans are per-file, so a cached pipe-chain verdict from a
        // previous file must not answer for this one.
        self.leading_dot_chains.clear();
        self.fn_table = Arc::new(FnTable::default());
        self.return_slots = Arc::new(ReturnSlots::default());
        self.vacuous_guards.clear();
        self.vacuous_helpers.clear();
        self.vacuous_map_results.clear();
        self.stmt_continuations.clear();
        self.formal_shadows.clear();

        // Pass 1: collect function definitions into the FnTable. We don't
        // emit diagnostics yet - the body's `return` types depend on the
        // table being fully populated.
        self.collect_fns(&file.stmts);

        // Pass 2 (fixpoint): refine each function's inferred return type
        // until the table stabilizes or we hit MAX_FIXPOINT_DEPTH.
        self.run_fixpoint();
        // The fixpoint walks functions from other files, so its last body's
        // span-keyed pipe-chain verdicts must not answer for this file's
        // top level in pass 3.
        self.leading_dot_chains.clear();
        self.known_vars = Arc::new(self.fn_table.known_vars.clone());
    }

    // Construct a checker that uses pre-populated function tables.
    // Used by `Project` for passes 1 and 2, where a single throwaway
    // checker owns the (mutable) tables and hands them back via
    // [`into_tables`]. The fresh checker starts with an empty
    // diagnostics vec and an empty `inferring` stack.
    //
    // [`into_tables`]: Checker::into_tables
    pub(crate) fn with_tables(path: &str, fn_table: FnTable, return_slots: ReturnSlots) -> Self {
        Self::with_tables_impl(path, Arc::new(fn_table), Arc::new(return_slots))
    }

    // Construct a checker that SHARES the given tables by `Arc` handle
    // (no deep clone). Used by `Project` pass 3, which is read-only on
    // the tables (every mutation site lives in passes 1/2). This is the
    // Sharing optimization: per-file diagnostic emission clones
    // only the refcounted handle, not the tables themselves.
    pub(crate) fn with_shared_tables(
        path: &str,
        fn_table: Arc<FnTable>,
        return_slots: Arc<ReturnSlots>,
    ) -> Self {
        Self::with_tables_impl(path, fn_table, return_slots)
    }

    /// Shared private constructor: builds a checker with the given
    /// (already-shared) tables and the standard default field list.
    /// The three public/crate constructors differ only in table
    /// ownership, so they delegate here rather than re-listing every
    /// field (keeps the field list in one place).
    fn with_tables_impl(
        path: &str,
        fn_table: Arc<FnTable>,
        return_slots: Arc<ReturnSlots>,
    ) -> Self {
        Self {
            typeshed: embedded_base(),
            user_stubs: Arc::new(BTreeMap::new()),
            box_modules: Arc::default(),
            box_package_cache: HashMap::new(),
            box_loading: Vec::new(),
            box_cycle: false,
            diagnostics: Vec::new(),
            declarations: Arc::new(declaration_check::DeclarationSet::default()),
            declaration_findings: Vec::new(),
            path: path.to_string(),
            native_path: None,
            source: String::new(),
            escaped_operator_bindings: false,
            escaped_slot_bindings: false,
            escaped_external_bindings: false,
            discarding: false,
            in_dead_arm: false,
            assertion_probe_spans: Vec::new(),
            fn_table,
            known_vars: Arc::new(HashSet::new()),
            namespace_superassigned: None,
            return_slots,
            refinement_reads: std::cell::RefCell::new(None),
            uncomputed_returns: FxSet::default(),
            refinement_dependencies: None,
            #[cfg(test)]
            refinement_counts: HashMap::new(),
            #[cfg(test)]
            block_walks: 0,
            inferring: Vec::new(),
            closure_depth: 0,
            loaded: Arc::new(HashSet::new()),
            bare_loaded: Arc::new(HashSet::new()),
            external_bindings: HashSet::new(),
            package_facts: Default::default(),
            namespace: None,
            imported_from: HashMap::new(),
            external_s3_methods: HashSet::new(),
            external_s3_method_functions: HashMap::new(),
            method_screens: std::sync::OnceLock::new(),
            load_bindings: HashMap::new(),
            deferred_captures: Vec::new(),
            superassigned_captures: Vec::new(),
            enclosing_formals: Vec::new(),
            frame_writes: Vec::new(),
            loop_frames: Vec::new(),
            journal_delta_cache: scope_journal::BranchChanges::default(),
            held_cast: None,
            caught_namespace_probe_depth: 0,
            #[cfg(test)]
            journal_branches: true,
            pipe_argument_types: HashMap::new(),
            leading_dot_chains: HashMap::new(),
            in_leading_dot_chain: false,
            boolean_context_span: None,
            capture_scopes: false,
            capture_references: false,
            reference_capture: None,
            scope_records: Vec::new(),
            scope_exit_paths: Vec::new(),
            assignment_types: None,
            vacuous_guards: Vec::new(),
            vacuous_helpers: FxMap::default(),
            vacuous_map_results: FxMap::default(),
            stmt_continuations: HashMap::new(),
            formal_shadows: Vec::new(),
            formal_reads: FxMap::default(),
            dynamic_closure_literals: Default::default(),
            load_hook_frames: Vec::new(),
            network_guarded_spans: Vec::new(),
            network_load_context_file: false,
            network_wrapper_cache: HashMap::new(),
            lazy_context_depth: 0,
        }
    }

    // Take ownership of this checker's tables. Used by `Project` to
    // move a populated `FnTable`/`ReturnSlots` out of a throwaway
    // checker and into a shared `Project`.
    pub(crate) fn into_tables(self) -> (FnTable, ReturnSlots) {
        // `Arc::unwrap_or_clone` avoids a deep clone when the checker is
        // the sole owner (always true for the pass-1/2 throwaway checkers
        // `Project` uses); falls back to a clone if shared.
        (
            Arc::unwrap_or_clone(self.fn_table),
            Arc::unwrap_or_clone(self.return_slots),
        )
    }

    // Pass 1: collect this file's function definitions into the shared
    // `FnTable` and harvest its `library()`/`require()` attachments in
    // the same walk — one collection pass instead of a fn-collection
    // walk plus a discarding inference walk (issue #178). Does NOT emit
    // diagnostics; returns the attachments for `Project::check` to
    // union across files.
    pub(crate) fn collect_file_fns(&mut self, file: &SourceFile) -> HashSet<String> {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.collect_fns(&file.stmts);
        self.harvest_attached_packages(&file.stmts)
    }

    /// Packages attached anywhere in `stmts` by `library(pkg)` /
    /// `require(pkg)`, collected on the shared walker (pure syntax, no
    /// inference; the callee must be the bare name — a string call head
    /// is R-legal and treated the same). Not a superset of the inference
    /// walk it replaced: direct calls after code the walker proves
    /// unreachable (past a `stop()`) are now included — the safe
    /// direction for a project-wide union — while the rare alias
    /// indirection `lib <- library; lib(dplyr)` is not.
    fn harvest_attached_packages(&self, stmts: &[Stmt]) -> HashSet<String> {
        use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
        use std::ops::ControlFlow;

        let mut attached = HashSet::new();
        let _ = walk_stmts(
            stmts,
            Walk::ALL,
            |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
                if let AstNode::Expr(Expr::Call { func, args, .. }) = node
                    && binding_name(func).is_some_and(ry_workspace::is_attach_call_name)
                    && let Some(package) = attached_package_name(args)
                {
                    attached.extend(
                        ry_workspace::attaching(package, &self.user_stubs).map(str::to_owned),
                    );
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
        attached
    }

    /// Overlay previously-refined return types onto the current return slots.
    ///
    /// Called before [`run_fixpoint`](Self::run_fixpoint) to seed the fixpoint
    /// with the previous solution. Functions whose definition
    /// has not changed and whose callees' return types are unchanged will
    /// keep their seeded value, reducing the number of fixpoint iterations
    /// needed to re-stabilise.
    ///
    /// Only functions that exist in both the current table and the seed map
    /// are updated. Functions new to the table (or absent from the seed)
    /// keep their pass-1 collection value. Affected functions also start fresh:
    /// an old seed can otherwise sustain a newly introduced recursive cycle.
    pub(crate) fn seed_return_types(
        &mut self,
        seed: &HashMap<String, ry_core::RType>,
        scope: &HashSet<String>,
    ) {
        for (name, uf) in self.fn_table.functions.live() {
            if scope.contains(name) {
                continue;
            }
            if let Some(t) = seed.get(name) {
                Arc::make_mut(&mut self.return_slots).set(uf.return_slot, t.clone());
            }
        }
    }

    /// Restore propagated caller-visible metadata for functions outside the
    /// current fixpoint scope. Pass-1 caches contain definition-local flags;
    /// without this seed, an unrelated incremental edit would silently drop
    /// quoting/defusing propagated from another function.
    pub(crate) fn seed_caller_visible_signatures(
        &mut self,
        seed: &HashMap<String, CallerVisibleSignature>,
        scope: &HashSet<String>,
    ) {
        let table = Arc::make_mut(&mut self.fn_table);
        for (name, function) in table.functions.live_iter_mut() {
            if scope.contains(name) {
                continue;
            }
            if let Some(signature) = seed.get(name) {
                function.seed_caller_visible_signature(signature);
            }
        }
    }

    // Pass 3: emit diagnostics for this file using the refined tables.
    // Diagnostics are appended to `self.diagnostics`; clear that vec
    // first if you want only this file's diagnostics. Returns the final
    // top-level scope (also returned by `check_with_scope`).
    pub(crate) fn emit_diagnostics(&mut self, file: &SourceFile) -> Scope {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.source.clone_from(&file.source);
        self.declaration_findings.clear();
        self.escaped_operator_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_operator(name));
        self.escaped_slot_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_slot(name));
        if let Some(types) = &mut self.assignment_types {
            types.clear();
        }
        // RY110 state is per-run: guards armed in this walk consume
        // demands in this walk, against this file's continuation and
        // shadow ranges. The guard-helper registry (issue #479) builds
        // here from the file's own top-level definitions, before the
        // walk, so use-before-def order cannot hide a helper.
        self.vacuous_guards.clear();
        self.vacuous_helpers.clear();
        self.vacuous_map_results.clear();
        self.stmt_continuations.clear();
        self.formal_shadows.clear();
        self.formal_reads.clear();
        self.assertion_probe_spans.clear();
        infer::vacuous::index_statement_continuations(
            &file.stmts,
            &mut self.stmt_continuations,
            &mut self.formal_shadows,
        );
        infer::index_formal_reads(&file.stmts, &mut self.formal_reads);
        self.index_vacuous_helpers(&file.stmts);
        self.dynamic_closure_literals = Default::default();
        infer::dynamic_closure::index_dynamic_closure_literals(
            &file.stmts,
            &mut self.dynamic_closure_literals,
        );
        self.network_guarded_spans.clear();
        self.network_wrapper_cache.clear();
        // Push/pop-balanced per file today; reset anyway so an early
        // unwind can never leak load-time framing into the next file.
        self.load_hook_frames.clear();
        self.lazy_context_depth = 0;
        self.closure_depth = 0;
        self.network_load_context_file = infer::network::load_context_file(
            &self.path,
            self.package_facts.source_package.is_some(),
        );
        infer::network::index_guarded_spans(
            &file.stmts,
            &self.stmt_continuations,
            &mut self.network_guarded_spans,
        );
        // Encoding problems come first: an undecodable or BOM-prefixed
        // file is the most fundamental way input can be malformed, and
        // R's parser rejects it before any syntax consideration.
        let encoding_flagged = self.emit_encoding_diagnostics(file);
        self.emit_parse_errors(file);
        let misparsed =
            !file.parse_errors.is_empty() || file.syntax_violations.iter().any(|v| v.misparsed);
        if !encoding_flagged && !misparsed {
            self.declaration_findings
                .extend(self.declarations.reports_for(&file.path));
        }
        // A recovered tree is partly invented by parser repair: the
        // statements, calls, and identifiers the checker walks can be
        // artifacts that exist nowhere in the source. Semantic rules
        // fired over them are noise on top of the actionable signal --
        // the RY000 parse failure itself (issue #380: corpus files with
        // RY000 also reported RY010 `variable `` is not bound`). The
        // walk below still runs so captures (scopes, references,
        // assignment types) stay available to editor features on files
        // that are merely mid-edit; only its diagnostics are dropped.
        // A file flagged for non-UTF-8 source or a leading BOM is
        // suppressed the same way (#376, #474): its tree is a faithful
        // parse of a lossy Latin-1 transcoding (or of text R's parser
        // refuses at 1:1), and R rejects the whole file regardless. So is
        // an error-free tree that misreads a region R stops at (#841:
        // `fjkdsfa 2` as two expressions, a dangling `else` or a stray
        // `_` placeholder as a symbol).
        let semantic_start = self.diagnostics.len();
        let mut scope = self.top_level_scope();
        if self.capture_references {
            self.reference_capture = Some(Box::new(reference_facts::ReferenceCapture::new(file)));
            self.start_reference_scope(&mut scope, whole_file_span(&file.source));
        }
        let superassigned = self
            .namespace_superassigned
            .as_deref()
            .unwrap_or(&self.fn_table.superassigned)
            .clone();
        self.superassigned_captures.push(superassigned);
        self.walk_block(&file.stmts, &mut scope, None);
        self.superassigned_captures.pop();
        if encoding_flagged || misparsed {
            self.diagnostics.truncate(semantic_start);
            // Declarations are semantic claims too. A repaired AST cannot
            // establish their attachment or a call/return mismatch.
            self.declaration_findings.clear();
        } else {
            self.diagnostics
                .extend(diagnostics::invalid_suppression_diagnostics(
                    &file.comments,
                    &file.source,
                    &self.path,
                ));
        }
        // The top level is itself a lexical scope in R; record it after
        // the walk so the snapshot reflects every top-level assignment.
        if self.capture_scopes {
            let record = ScopeRecord {
                kind: ScopeRecordKind::Top,
                name: None,
                span: whole_file_span(&self.source),
                params: Vec::new(),
                scope: scope.clone(),
            };
            self.scope_records.push(record);
        }
        scope
    }

    /// Opt this checker into snapshotting every completed lexical scope
    /// during the diagnostic walk. See [`ScopeRecord`].
    pub fn enable_scope_capture(&mut self) {
        self.capture_scopes = true;
    }

    /// Take the scopes recorded since the last call. Empty unless
    /// [`enable_scope_capture`](Self::enable_scope_capture) was called.
    pub fn take_scope_records(&mut self) -> Vec<ScopeRecord> {
        std::mem::take(&mut self.scope_records)
    }

    /// Capture inferred types at identifier assignments during the diagnostic
    /// walk. Types describe the assigned value, not the scope's final state.
    /// Coverage follows that walk; unknown types and unvisited code can be absent.
    pub fn enable_assignment_capture(&mut self) {
        self.assignment_types = Some(HashMap::new());
    }

    /// Take assignment types from the latest check, sorted by source position.
    /// Repeated observations of one source site are joined. This is inference
    /// evidence, not a guarantee about execution or symbol identity.
    pub fn take_assignment_types(&mut self) -> Vec<(Span, RType)> {
        let mut records: Vec<_> = self
            .assignment_types
            .as_mut()
            .map(|types| types.drain().collect())
            .unwrap_or_default();
        records.sort_by_key(|(span, _)| (span.start, span.end));
        records
    }

    /// Open a frame for the `return()` paths of the function body about to
    /// be walked in `body`. Pair with [`Self::end_exit_paths`].
    pub(crate) fn begin_exit_paths(&mut self, body: &Scope) {
        if self.capture_scopes {
            self.scope_exit_paths.push((ExitFrame::of(body), None));
        }
    }

    pub(crate) fn end_exit_paths(&mut self) -> Option<Box<Scope>> {
        if self.capture_scopes {
            self.scope_exit_paths.pop().and_then(|(_, paths)| paths)
        } else {
            None
        }
    }

    // Snapshot one completed function-body scope. Called at the end of
    // `walk_stmt`'s two function-definition arms; `discarding` guards the
    // fixpoint / signature-building re-walks of the same body. A call can
    // leave through `return()` as well as by falling through, so the
    // snapshot joins `returned` (those paths) into the final state.
    pub(crate) fn record_scope(
        &mut self,
        name: Option<&str>,
        span: Span,
        params: &[Param],
        scope: &Scope,
        returned: Option<Box<Scope>>,
    ) {
        if !self.capture_scopes || self.discarding {
            return;
        }
        let mut exit = Some(Box::new(scope.clone()));
        if let Some(returned) = returned {
            infer::loops::join_path(&mut exit, &returned);
        }
        let scope = *exit.expect("scope exit state");
        self.scope_records.push(ScopeRecord {
            kind: ScopeRecordKind::Function,
            name: name.map(str::to_string),
            span,
            params: params.iter().map(|p| (p.name.clone(), p.span)).collect(),
            scope,
        });
    }

    pub fn take_diagnostics(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// Install explicit structured source records for the next check.
    /// Recognition alone is not adoption: only records whose evidence use is
    /// `AdoptedContract` can affect body assumptions or produce mismatches.
    /// Callers re-install records after annotation-only source edits.
    pub fn set_declaration_records(
        &mut self,
        records: Vec<ry_core::declarations::DeclarationRecord>,
    ) {
        self.declarations = Arc::new(declaration_check::DeclarationSet::new(records));
        self.declaration_findings.clear();
    }

    pub(crate) fn set_shared_declarations(
        &mut self,
        declarations: Arc<declaration_check::DeclarationSet>,
    ) {
        self.declarations = declarations;
    }

    /// Original records, including unadopted and unsupported entries, for
    /// the adapter/export layer. This does not imply successful checking.
    pub fn declaration_records(&self) -> &[ry_core::declarations::DeclarationRecord] {
        self.declarations.records()
    }

    /// Findings from the latest check, separate from existing R diagnostics.
    /// The first public provider adapter maps these to rule codes.
    pub fn declaration_findings(&self) -> &[DeclarationFinding] {
        &self.declaration_findings
    }

    pub fn take_declaration_findings(&mut self) -> Vec<DeclarationFinding> {
        std::mem::take(&mut self.declaration_findings)
    }

    /// Build the outermost scope for a checked file. Shiny app fragments are
    /// sourced inside a server function, where these names are supplied by
    /// Shiny rather than assigned in the fragment itself.
    fn top_level_scope(&self) -> Scope {
        let mut scope = Scope::default();
        if self
            .external_bindings
            .contains(ry_core::SERIALIZED_BINDINGS_UNENUMERABLE)
        {
            scope.mark_search_path_unknown();
        }
        if self
            .external_bindings
            .contains(ry_core::PARTIAL_STUB_BINDINGS_OPEN)
        {
            scope.mark_partial_stub_open();
        }
        for name in builtin_environment_bindings(&self.path) {
            scope.insert(*name, RType::unknown());
        }
        scope
    }

    // Seed the loaded-packages set. Called by `Project` (with the
    // union of `ry.toml` `packages` and every file's `library`/
    // `require` calls) before pass-3 emission, and
    // by the CLI for single-file `Checker` paths. The dplyr NSE verbs
    // consult this set to decide whether to apply dplyr semantics.
    pub fn set_loaded(&mut self, loaded: HashSet<String>) {
        self.bare_loaded = Arc::new(loaded.clone());
        self.loaded = Arc::new(loaded);
    }

    pub(crate) fn set_shared_loaded(&mut self, loaded: Arc<HashSet<String>>) {
        self.loaded = loaded;
    }

    pub(crate) fn set_bare_loaded(&mut self, loaded: HashSet<String>) {
        self.bare_loaded = Arc::new(loaded);
    }

    pub(crate) fn set_shared_known_vars(&mut self, known_vars: Arc<HashSet<String>>) {
        self.known_vars = known_vars;
    }

    /// `None` falls back to `fn_table.superassigned`.
    pub(crate) fn set_namespace_superassigned(
        &mut self,
        superassigned: Option<Arc<HashSet<String>>>,
    ) {
        self.namespace_superassigned = superassigned;
    }

    /// Install runtime stubs for this checker. A matching package replaces
    /// the embedded package wholesale; `base` replaces the embedded base
    /// database for every lookup made by this checker.
    pub fn set_user_stubs(&mut self, stubs: Arc<BTreeMap<String, Typeshed>>) {
        self.typeshed = stubs
            .get("base")
            .cloned()
            .map(Arc::new)
            .unwrap_or_else(embedded_base);
        self.user_stubs = stubs;
    }

    pub(crate) fn set_box_modules(&mut self, modules: Arc<box_imports::BoxModules>) {
        self.box_modules = modules;
        self.box_package_cache.clear();
    }

    pub(crate) fn package_typeshed(&self, package: &str) -> Option<&Typeshed> {
        package_stub(&self.user_stubs, package)
    }

    /// Conservative gate for cross-package injection scans (see
    /// `infer_injected_call`): an embedded stub that declares no
    /// `injects` cannot contribute a signature, and skipping it keeps
    /// the package from being parsed at all. User stubs shadow
    /// embedded data and are always scanned.
    pub(crate) fn package_may_inject(&self, package: &str) -> bool {
        self.user_stubs.contains_key(package) || package_has_injects(package)
    }

    /// Conservative gate for cross-package S3 method scans (see
    /// `s3_lookup_method` and `s3_dispatch_miss`): an embedded stub
    /// that ships no S3 methods cannot contribute, and skipping it
    /// keeps the package from being parsed at all. User stubs shadow
    /// embedded data and are always scanned.
    pub(crate) fn package_may_declare_s3(&self, package: &str) -> bool {
        self.user_stubs.contains_key(package) || package_has_s3_methods(package)
    }

    pub(crate) fn package_is_known(&self, package: &str) -> bool {
        self.user_stubs.contains_key(package) || is_known_package(package)
    }

    pub(crate) fn package_is_partial(&self, package: &str) -> bool {
        ry_typeshed::package_is_partial(&self.user_stubs, package)
    }

    pub(crate) fn package_has_complete_exports(&self, package: &str) -> bool {
        ry_typeshed::package_has_complete_exports(&self.user_stubs, package)
    }

    /// All package names with typeshed signatures, in resolution
    /// order: the embedded known packages, then user-stub packages
    /// that do not shadow a known one. Each name appears once. The
    /// iterator chains over static data and the stub map directly, so
    /// no per-call `Vec` is allocated (callers iterate inside nested
    /// loops over loaded packages).
    pub(crate) fn available_package_names<'a>(&'a self) -> impl Iterator<Item = &'a str> + 'a {
        known_packages().map(|package| package as &'a str).chain(
            self.user_stubs
                .keys()
                .map(String::as_str)
                .filter(|package| *package != "base" && !is_known_package(package)),
        )
    }

    // Seed opaque bindings established by metadata for this source file.
    pub fn set_external_bindings(&mut self, bindings: HashSet<String>) {
        self.external_bindings = bindings;
        self.method_screens = std::sync::OnceLock::new();
        self.refresh_escaped_bindings();
    }

    pub fn set_package_facts(&mut self, facts: ry_workspace::PackageFacts) {
        self.namespace = facts.source_package.clone();
        self.package_facts = facts;
    }

    fn refresh_escaped_bindings(&mut self) {
        self.escaped_slot_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_slot(name));
        self.escaped_external_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| name.contains('\\'));
    }

    pub fn set_imported_from(&mut self, imports: HashMap<String, String>) {
        self.imported_from = imports;
        self.method_screens = std::sync::OnceLock::new();
        self.refresh_escaped_bindings();
    }

    pub fn set_external_s3_methods(&mut self, methods: HashSet<(String, String)>) {
        self.external_s3_methods = methods;
        self.method_screens = std::sync::OnceLock::new();
    }

    pub fn set_external_s3_method_functions(
        &mut self,
        functions: HashMap<(String, String), String>,
    ) {
        self.external_s3_method_functions = functions;
        self.method_screens = std::sync::OnceLock::new();
    }

    pub fn set_load_bindings(&mut self, bindings: HashMap<usize, HashSet<String>>) {
        self.load_bindings = bindings;
    }
}

fn embedded_base() -> Arc<Typeshed> {
    static BASE: std::sync::OnceLock<Arc<Typeshed>> = std::sync::OnceLock::new();
    Arc::clone(
        BASE.get_or_init(|| Arc::new(load_base_cached().expect("typeshed must load").clone())),
    )
}

/// Span covering the entire file, used as the top-level scope record's
/// extent so position queries anywhere in the file resolve to it.
fn whole_file_span(source: &str) -> Span {
    let line = source.matches('\n').count();
    let col = source
        .rsplit_once('\n')
        .map(|(_, last)| last.len())
        .unwrap_or(source.len());
    Span::new(0, source.len(), line, col)
}

/// FxHash-style hasher (the rustc-hash algorithm) for checker-internal
/// maps keyed by short source identifiers.
///
/// Inference clones [`Scope`] for every branch merge and speculative
/// walk, re-hashing every binding name each time; with SipHash that
/// hashing shows up as a top cost in profiles of large projects. FxHash
/// trades SipHash's collision guarantees (irrelevant here: keys are
/// identifiers from the project's own sources, not adversarial input)
/// for roughly an order of magnitude fewer instructions per key.
/// Lookup results are identical to any other hasher, and diagnostics
/// are order-sorted before printing, so observable behavior is
/// unchanged.
#[derive(Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, value: u64) {
        self.hash = (self.hash.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while rest.len() >= 8 {
            self.add_to_hash(u64::from_ne_bytes(rest[..8].try_into().unwrap()));
            rest = &rest[8..];
        }
        if rest.len() >= 4 {
            self.add_to_hash(u32::from_ne_bytes(rest[..4].try_into().unwrap()) as u64);
            rest = &rest[4..];
        }
        if rest.len() >= 2 {
            self.add_to_hash(u16::from_ne_bytes(rest[..2].try_into().unwrap()) as u64);
            rest = &rest[2..];
        }
        if !rest.is_empty() {
            self.add_to_hash(rest[0] as u64);
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add_to_hash(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add_to_hash(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

/// Map/set aliases with [`FxHasher`]; see the hasher's doc comment for
/// why the checker uses them for identifier-keyed collections.
pub type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;
pub type FxSet<K> = HashSet<K, std::hash::BuildHasherDefault<FxHasher>>;
/// A persistent [`FxMap`]: `clone` is O(1) and shares structure, so entering
/// a child frame does not copy every enclosing binding (issue #697).
pub type PersistentMap<K, V> = imbl::GenericHashMap<
    K,
    V,
    std::hash::BuildHasherDefault<FxHasher>,
    imbl::shared_ptr::DefaultSharedPtr,
>;

/// A scope's bindings. The map is persistent, and the number of escaped
/// (`\`) names is kept up to date, so the escaped-spelling guards need not
/// scan every name on each assignment (issue #697).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bindings {
    map: PersistentMap<String, RType>,
    escaped_names: usize,
}

impl std::ops::Deref for Bindings {
    type Target = PersistentMap<String, RType>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Bindings {
    pub fn insert(&mut self, name: String, ty: RType) -> Option<RType> {
        let escaped = name.contains('\\');
        let previous = self.map.insert(name, ty);
        if escaped && previous.is_none() {
            self.escaped_names += 1;
        }
        previous
    }

    pub fn remove(&mut self, name: &str) -> Option<RType> {
        let previous = self.map.remove(name);
        if previous.is_some() && name.contains('\\') {
            self.escaped_names -= 1;
        }
        previous
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.escaped_names = 0;
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut RType> {
        self.map.get_mut(name)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut RType)> {
        self.map.iter_mut()
    }

    pub(crate) fn has_escaped_names(&self) -> bool {
        self.escaped_names > 0
    }
}

impl FromIterator<(String, RType)> for Bindings {
    fn from_iter<I: IntoIterator<Item = (String, RType)>>(iter: I) -> Self {
        let mut bindings = Self::default();
        for (name, ty) in iter {
            bindings.insert(name, ty);
        }
        bindings
    }
}

impl IntoIterator for Bindings {
    type Item = (String, RType);
    type IntoIter = <PersistentMap<String, RType> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.map.into_iter()
    }
}

impl<'a> IntoIterator for &'a Bindings {
    type Item = (&'a String, &'a RType);
    type IntoIter = imbl::hashmap::Iter<'a, String, RType, imbl::shared_ptr::DefaultSharedPtr>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

#[cfg(test)]
mod tests;
