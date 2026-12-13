use super::*;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr, walk_stmts};
use std::ops::ControlFlow;

/// Quick literal-only inference for function parameter defaults. We
/// don't have a scope yet at the point of `record_fn`, but for typed
/// defaults (`x = 1L`, `trim = 0`, `verbose = TRUE`) the literal
/// carries enough information.
pub(crate) fn infer_literal_default(e: &Expr) -> RType {
    match e {
        Expr::Logical(_, _) => {
            let mut result = RType::scalar(Mode::Logical);
            result.value_facts.all_values_known = true;
            result
        }
        Expr::Integer(value, _) => RType::scalar(Mode::Integer)
            .with_value_facts(ry_core::types::ValueFacts::exact_number(*value as f64)),
        Expr::Double(value, _) => RType::scalar(Mode::Double)
            .with_value_facts(ry_core::types::ValueFacts::exact_number(*value)),
        Expr::String(text, _) => RType::scalar(Mode::Character).with_string_literal(text),
        Expr::Null(_) => RType::new(Mode::Null, Length::Zero),
        Expr::Na(t, _) => {
            let mut result = t.clone();
            result.value_facts.prior_na = true;
            result.value_facts.all_values_known = true;
            result
        }
        // Anything more complex (call, ident, binop) needs a scope; defer
        // to the first fixpoint iteration by starting as UNKNOWN.
        _ => RType::unknown(),
    }
}

/// True if `e` is syntactically a `return(...)` call.
pub(crate) fn is_return_call(e: &Expr) -> bool {
    matches!(e, Expr::Call { func, .. }
        if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "return"))
}

/// True if the string is an R operator symbol that might be referenced
/// as a (possibly backtick-quoted) identifier, e.g. `+`, `*`, `<-`.
/// These are commonly user-defined or package-imported operators that
/// the checker cannot resolve against any scope, typeshed, or FnTable.
/// Used to suppress spurious RY010 (unbound variable) on such names.
///
/// This list deliberately covers a different set than
/// [`crate::semantic_lists::OPERATORS`]: RY010 suppression wants every
/// plain operator token (Logic, assignment, sequence, and access
/// operators included), while operator S3 dispatch is modeled only for
/// the Arith + Compare members (see [`is_operator_generic`]). The
/// `%`-wrapped operators (`%%`, `%/%`, user-defined `%foo%`) are absent
/// because the call site tests `contains('%')` before consulting this
/// predicate, so the two lists must not be unified.
pub(crate) fn is_operator_symbol(s: &str) -> bool {
    matches!(
        s,
        "+" | "-"
            | "*"
            | "/"
            | "^"
            | "<"
            | ">"
            | "<="
            | ">="
            | "=="
            | "!="
            | "&"
            | "|"
            | "&&"
            | "||"
            | "!"
            | ":"
            | "<-"
            | "<<-"
            | "="
            | "~"
            | "$"
            | "@"
            | "?"
    )
}

pub(crate) fn span_of(e: &Expr) -> Span {
    match e {
        Expr::Logical(_, s) => *s,
        Expr::Integer(_, s) => *s,
        Expr::Double(_, s) => *s,
        Expr::String(_, s) => *s,
        Expr::Null(s) => *s,
        Expr::Na(_, s) => *s,
        Expr::Ident { span, .. } => *span,
        Expr::Call { span, .. } => *span,
        Expr::BinOp { span, .. } => *span,
        Expr::UnaryOp { span, .. } => *span,
        Expr::Index { span, .. } => *span,
        Expr::Function { span, .. } => *span,
        Expr::Block { span, .. } => *span,
        Expr::If { span, .. } => *span,
        Expr::Unknown(s) | Expr::Missing(s) => *s,
    }
}

/// RY040's missing-list-field case is intentionally limited to a complete
/// schema built by a local `list(...)` expression.  Imported data-frame
/// schemas and transformed/narrowed values can look equally complete, but
/// their absent fields are not strong enough evidence for an arithmetic
/// diagnostic.
///
/// A literal `NULL` is written on purpose (ggplot2 layer chains end in
/// `+ NULL`), so it proves the primitive result only when `other` is known
/// to carry no class attribute. An opaque or classed operand may dispatch
/// to a method that accepts NULL (issue #707). A missing list field is an
/// accidental NULL and stays actionable whatever it meets.
pub(crate) fn known_null_arithmetic_operand(expr: &Expr, other: &RType, scope: &Scope) -> bool {
    if matches!(expr, Expr::Null(_)) {
        return other.mode == Mode::Null || (other.mode.is_atomic() && other.class.is_classless());
    }
    let Expr::Index {
        base, kind, args, ..
    } = expr
    else {
        return false;
    };
    let Some(field) = assigned_column_name(*kind, args) else {
        return false;
    };
    let Expr::Ident { name, .. } = base.as_ref() else {
        return false;
    };
    scope
        .get(name)
        .and_then(|ty| ty.columns.as_ref())
        .is_some_and(|schema| {
            schema.locally_constructed
                && schema.complete
                && schema.get(field).is_none()
                && (*kind != IndexKind::Dollar || schema.unique_prefix_match(field).is_none())
        })
}

/// A literal `NULL` beside an operand not proven classless: an `Ops` method
/// R finds at runtime may accept it, so a primitive miss proves nothing.
pub(crate) fn dispatchable_null_operand(expr: &Expr, other: &RType) -> bool {
    matches!(expr, Expr::Null(_)) && !other.class.is_classless()
}

/// Functions whose arguments are bare symbols (NSE), not expressions.
/// When these are called, the checker does NOT evaluate the arguments
/// as variable references, preventing spurious RY010 warnings.
///
/// This is the FALLBACK half of the NSE knowledge. The stub-driven half
/// is the per-signature `eval` metadata in the typeshed: a function
/// whose stub declares `quoted_expression`, `captures_promise`,
/// `quoted_symbol`, `data_mask`, or `tidy_select` parameters reaches
/// that metadata only without an entry here — `is_nse_symbol_fn`
/// intercepts before signature resolution and shadows the stub. Add a
/// name here only when no stub declares its evaluation mode. The guard
/// test `nse_symbol_fallback_does_not_overlap_stub_eval_modes` fails
/// both when a member gains a stub `eval` entry AND when a member ships
/// a stub without `eval` fields — an absent `eval` block is the stub's
/// declaration of ordinary eager evaluation, not a blank to fill from
/// this list.
///
/// A member must actually be NSE. rlang's `sym`, `abort`, `inform`,
/// `new_formula`, and `new_quosure` were removed for evaluating their
/// arguments eagerly (verified in R: `rlang::sym(undefined_name)` errors
/// with "object not found"), so suppressing RY010 inside them hid real
/// undefined-name bugs.
///
/// Stub coverage is genuinely absent for every member (issue #41):
///   * base: `makeActiveBinding` has no stub.
///   * rlang: `defuse` and `tidyeval_data` are unexported and ship no
///     stub.
///   * tidyselect's stub does not declare `peek_vars`. `all_vars` is
///     not here: dplyr — the package it is called through — declares
///     `expr: data_mask` for it.
pub(crate) const NSE_SYMBOL_FNS: &[&str] = &[
    // rlang NSE
    "defuse",
    "tidyeval_data",
    // tidyselect package functions
    "peek_vars",
    // base NSE helpers
    "makeActiveBinding",
];

pub(crate) fn is_nse_symbol_fn(name: &str) -> bool {
    let name = crate::semantic_lists::bare_name(name);
    NSE_SYMBOL_FNS.contains(&name)
}

/// Whether `name` is an operator that ry models as an S3 generic, e.g. the
/// `+` in `` `+.widget` ``. This is exactly the Arith + Compare operator
/// set registered as [`crate::semantic_lists::OPERATORS`] and already used
/// by the S3 method-name splitter, so the predicate reads that constant
/// rather than restating the symbols; the two users cannot drift apart.
///
/// Membership is pinned to R's own Arith and Compare group definitions by
/// the oracle test in `tests/semantic_lists.rs`. Logic and other operator
/// tokens are deliberately outside the set: they are RY010-suppression
/// operator symbols (see [`is_operator_symbol`]), not modeled generics.
pub(crate) fn is_operator_generic(name: &str) -> bool {
    crate::semantic_lists::OPERATORS.contains(&name)
}

/// Bind what R's dispatcher puts in every S3 method frame: `.Generic`,
/// `.Method`, `.Class`, and `.Group` (`""` outside group dispatch).
pub(crate) fn insert_s3_dispatch_context(scope: &mut Scope) {
    scope.insert(".Generic", RType::scalar(Mode::Character));
    scope.insert(".Method", RType::new(Mode::Character, Length::Unknown));
    scope.insert(".Class", RType::new(Mode::Character, Length::Unknown));
    scope.insert(".Group", RType::scalar(Mode::Character));
}

/// Names assigned anywhere in a body, for closure-capture candidates.
/// Enters assignment values, `if`/`for`/`while` statement bodies,
/// braced-block values, and `if`-expression branches; records the names
/// bound by plain assignments, `for` iterators, function definitions,
/// and expression-position `<-`/`<<-`. Skips function bodies, control
/// tests (`if`/`while` conditions, `for` iterators), the assignment
/// target and `<-`/`<<-` left-operand subtrees (only the bound name is
/// recorded -- R does not evaluate them), and every expression form
/// except blocks, `if`, and assignment operators.
pub(crate) fn assigned_names_in_body(body: &[Stmt]) -> HashSet<String> {
    let mut names = HashSet::new();
    let _ = walk_stmts(
        body,
        Walk {
            assign_targets: false,
            assign_operands: false,
            fn_bodies: false,
            control_tests: false,
            ..Walk::ALL
        },
        |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
            match node {
                AstNode::Stmt(Stmt::Assign { target, .. }) => {
                    if let Expr::Ident { name, .. } = target {
                        names.insert(name.clone());
                    }
                }
                AstNode::Stmt(Stmt::For { name, .. }) => {
                    names.insert(name.clone());
                }
                AstNode::Expr(Expr::BinOp {
                    op: BinOpKind::Assign | BinOpKind::SuperAssign,
                    lhs,
                    ..
                }) => {
                    if let Expr::Ident { name, .. } = lhs.as_ref() {
                        names.insert(name.clone());
                    }
                }
                // Blocks and `if` expressions carry further statements;
                // the control_tests=false knob already prunes their
                // conditions. Every other expression form cannot
                // introduce names: calls, indexing, and literals only
                // read, and only assignment operators bind from
                // expression position.
                AstNode::Expr(Expr::Block { .. } | Expr::If { .. }) => {}
                AstNode::Expr(_) => return ControlFlow::Continue(Descend::Skip),
                AstNode::Stmt(_) => {}
            }
            ControlFlow::Continue(Descend::Into)
        },
    );
    names
}

/// The enclosing-scope bindings a function body may write through
/// superassignment (`x <<- v` / `v ->> x`), collected syntactically at
/// any nesting depth (issue #374).
///
/// `<<-` assigns in the nearest enclosing environment that already binds
/// the name, creating it in the global environment when none does; it
/// never writes the writing closure's own frame (verified against R:
/// `f <- function(x) { x <<- 10; x }` leaves the formal untouched and
/// rebinds the file-level `x`). The checker's flat scope tables cannot
/// name that frame statically, and whether the closure has run before a
/// given read is call-graph evidence ry does not have. The conservative
/// model is therefore the issue's stated strategy: every name targeted
/// by a write that can reach the definition scope -- a write directly
/// in the body, or one nested in a closure whose intervening frames do
/// not intercept it, a prune plain-name rebinding earns but complex
/// targets never do (see [`InterveningFormals`]) -- becomes
/// unknown-typed in the definition scope once the definition is walked.
/// Joining the write's type instead would keep the stale initial branch
/// (the `token <- NULL` before `token <<- 'EOF'`) inside the union, and
/// a union member R provably rejects as a condition (zero-length
/// `NULL`) still flags the whole union, so the RY001/RY010 family the
/// join targets would keep firing.
#[derive(Debug, Default)]
pub(crate) struct SuperassignmentWrites {
    /// Rebound names: plain identifier or string-literal targets
    /// (`token <<- value`), plus the root names of complex targets --
    /// `state$key <<- v` and `class(x) <<- v` rebind or mutate the
    /// object bound at the root, whose declared members are then
    /// unprovable.
    pub(crate) names: HashSet<String>,
    /// A target whose rebound root cannot be named (`f()$a <<- v`), so
    /// no single binding summarizes the write.
    pub(crate) opaque: bool,
}

impl SuperassignmentWrites {
    /// Install the collected writes as type updates in `scope`: every
    /// rebound name becomes unknown-typed (also silencing RY010 reads of
    /// a name that only ever materializes through `<<-`), and an opaque
    /// target discards all value facts because no single binding
    /// summarizes the write.
    pub(crate) fn apply(&self, scope: &mut Scope) {
        for name in &self.names {
            scope.insert(name.clone(), RType::unknown());
        }
        if self.opaque {
            scope.invalidate_unknown_effects();
        }
    }
}

/// The single binding a `<<-` target rebinds, as a name. Mirrors the
/// R6 member-rebinding shape in `r6_rebound_members`: a plain
/// identifier or string-literal target names itself, a subscripted
/// target rebinds its base (`state$key <<- v` writes `state`'s
/// binding), and a call-form target is a replacement-function
/// assignment rebinding its first argument (`class(x) <<- v`). `None`
/// when no single name summarizes the write (`f()$a <<- v`).
fn superassignment_root(target: &Expr) -> Option<String> {
    match target {
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.clone()),
        Expr::Index { base, .. } => superassignment_root(base),
        Expr::Call { args, .. } => args
            .first()
            .map(|first| &first.value)
            .and_then(superassignment_root),
        _ => None,
    }
}

/// Whether a `<<-` target is a plain name: the identifier or
/// string-literal spelling itself, not a subscripted or call-form
/// target that [`superassignment_root`] reduces to a name.
///
/// The split matters for interception: a plain target rebinds one
/// binding, so an intervening formal fully absorbs the write, while a
/// complex target fetches the object through that formal and modifies
/// it (R's `*tmp*` protocol), which for a reference-typed root -- an
/// environment or R6 object shared between the formal and the
/// definition scope -- mutates the object in place, a write every
/// binding observes (probe: `env <- new.env(); outer <- function(env)
/// { inner <- function() env$key <<- TRUE }; outer(env)()` flips the
/// file-level `env$key`, while the same shape through a list root
/// writes only the formal's copy).
fn plain_superassignment_target(target: &Expr) -> bool {
    matches!(target, Expr::Ident { .. } | Expr::String(..))
}

/// The formal-parameter names bound by the function frames between a
/// nested `<<-` and the scope whose statements are being scanned.
///
/// `x <<- v` inside a closure F searches F's parent chain -- never F's
/// own frame -- so a PLAIN write reaches the scanned scope only when
/// no frame between the writing closure and that scope binds the name.
/// In R, `outer <- function(x) { inner <- function() x <<- TRUE }`
/// rebinds `outer`'s formal when `inner` runs; the file-level `x` is
/// untouched (an enclosing local `<-` intercepts the same way, a corner
/// this tracker deliberately leaves conservative -- see below). A
/// frame's formals therefore exclude a plain-name write from the
/// collector's results; the writing frame's own formals never do,
/// because `<<-` skips that frame entirely.
///
/// Complex targets (subscripted `env$key <<- v`, call-form `class(x)
/// <<- v`) are never excluded: R evaluates them by fetching the root
/// object through the intercepting binding and modifying it, so when
/// the root is reference-typed and shared with the definition scope
/// the mutation happens in place and the definition scope observes it
/// (verified in R: `outer <- function(e2) { inner3 <- function()
/// class(e2) <<- "foo" }; outer(e2)()` retags the file-level
/// environment). Recording those roots unconditionally errs toward
/// silence, the same tradeoff as the locals corner below.
///
/// The walker reports only the number of function bodies entered, so
/// the tracker keys each literal's formals by the walk depth at which
/// the literal itself appears. Pre-order DFS keeps that sound without
/// post-order pops: a node at depth `k` sits in the body of the most
/// recent literal visited at depth `k - 1`, and that literal's own
/// ancestors are the most recent literals at every shallower depth. A
/// sibling literal overwrites its depth's entry before the only subtree
/// that could read it (its own body) is walked.
///
/// Only formals are tracked, not locals assigned in the intermediate
/// frames. R intercepts through those locals too (`outer <- function()
/// { y <- 1; inner <- function() y <<- TRUE }` rebinds `outer`'s local),
/// but treating every plain assignment as a potential interception
/// would suppress the same diagnostics the collector exists to keep
/// alive; the corner errs toward recording the write, which silences at
/// most the one outer binding.
#[derive(Debug, Default)]
struct InterveningFormals {
    /// `frames[d]`: formals of the most recent function literal visited
    /// at walk depth `d`; that literal's body is the depth-`d + 1`
    /// subtree.
    frames: Vec<HashSet<String>>,
    /// Formals of the function whose body starts a
    /// [`superassignment_writes`] walk: its frame is the first one a
    /// depth-1 write searches before the scanned scope. The
    /// expression-position twin starts inside a `local({...})`-style
    /// block that binds nothing initially, so it keeps this empty.
    root: HashSet<String>,
}

impl InterveningFormals {
    /// Formals of the function whose body the statement walk starts
    /// from (its literal is outside the walked slice).
    fn with_root(params: &[Param]) -> Self {
        InterveningFormals {
            frames: Vec::new(),
            root: params.iter().map(|p| p.name.clone()).collect(),
        }
    }

    /// Record that the literal visited at `depth` binds `params`.
    fn enter(&mut self, depth: usize, params: &[Param]) {
        if self.frames.len() <= depth {
            self.frames.resize(depth + 1, HashSet::new());
        }
        self.frames[depth] = params.iter().map(|p| p.name.clone()).collect();
    }

    /// Whether a `<<-` at `depth` targeting `name` is intercepted by a
    /// frame between the writing frame and the scanned scope. The
    /// writing frame is the literal entered at `depth - 1` (the scanned
    /// statements themselves at `depth` 0), and `<<-` skips it; every
    /// frame after it on the chain to the scanned scope -- the walked
    /// body's own function for a statement walk, then each intervening
    /// literal's frame -- intercepts the write in R.
    fn intercepts(&self, depth: usize, name: &str) -> bool {
        (depth > 0 && self.root.contains(name))
            || self.frames[..depth.saturating_sub(1)]
                .iter()
                .any(|frame| frame.contains(name))
    }

    /// One pre-order visit. Function literals contribute their formals
    /// to the frame stack; a superassignment contributes its target
    /// unless an intervening frame intercepts the name.
    fn visit(
        &mut self,
        node: AstNode<'_>,
        depth: usize,
        writes: &mut SuperassignmentWrites,
    ) -> Descend {
        match node {
            AstNode::Expr(Expr::Function { params, .. })
            | AstNode::Stmt(Stmt::FunctionDef { params, .. }) => self.enter(depth, params),
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::SuperAssign,
                lhs,
                ..
            }) => match superassignment_root(lhs) {
                // A complex target mutates the object fetched through
                // any intercepting binding, so an in-place write to a
                // shared reference-typed root still reaches the scanned
                // scope; the root is recorded regardless of nesting.
                Some(name) if !plain_superassignment_target(lhs) => {
                    writes.names.insert(name);
                }
                Some(name) if !self.intercepts(depth, &name) => {
                    writes.names.insert(name);
                }
                // An intercepted plain rebind lands in the intervening
                // frame's own binding; the scanned scope never sees it.
                Some(_) => {}
                // A root that cannot be named could hit any binding, so
                // the write stays opaque regardless of nesting.
                None => writes.opaque = true,
            },
            _ => {}
        }
        Descend::Into
    }
}

/// Collect every superassignment target in `body` that can reach the
/// scope where the function (`params`/`body`) is defined, entering
/// nested function bodies, control-flow tests, and block values. Both
/// the statement form (`x <<- v` lowers to `Stmt::Assign` carrying a
/// `SuperAssign` marker around the value) and expression position
/// (`y <- (x <<- v)`) present the marker as an `Expr::BinOp`.
///
/// Writes nested in closures defined inside `body` are included only
/// when no intervening frame binds the name as a formal -- a rule that
/// prunes plain-name rebinding only; complex-target roots are always
/// included ([`InterveningFormals`]).
pub(crate) fn superassignment_writes(params: &[Param], body: &[Stmt]) -> SuperassignmentWrites {
    let mut writes = SuperassignmentWrites::default();
    let mut formals = InterveningFormals::with_root(params);
    let _ = walk_stmts(
        body,
        Walk::ALL,
        |node: AstNode<'_>, depth: usize| -> ControlFlow<(), Descend> {
            ControlFlow::Continue(formals.visit(node, depth, &mut writes))
        },
    );
    writes
}

/// The expression-position twin of [`superassignment_writes`], for
/// argument-supplied code blocks (`local({...})`, testthat blocks)
/// whose `<<-` writes -- nested closure bodies included, because those
/// closures outlive the block -- reach the caller's frame. The block
/// evaluates in a fresh child environment that binds nothing, so a
/// depth-0 write always climbs to the caller; deeper writes are pruned
/// by the same intervening-formal rule.
pub(crate) fn superassignment_writes_in_expr(expr: &Expr) -> SuperassignmentWrites {
    let mut writes = SuperassignmentWrites::default();
    let mut formals = InterveningFormals::default();
    let _ = walk_expr(
        expr,
        Walk::ALL,
        |node: AstNode<'_>, depth: usize| -> ControlFlow<(), Descend> {
            ControlFlow::Continue(formals.visit(node, depth, &mut writes))
        },
    );
    writes
}

/// The `<<-` targets of closures nested in a function `body` that can
/// land in the frame the body runs in, or further out (issue #706). The
/// body's own direct writes are left out: they skip its frame, so a
/// closure reading the body's local keeps seeing the unchanged binding.
/// Code passed to `local()` or a testthat verb runs in a child of the
/// body's frame, so its direct writes do land there and are kept. A
/// direct complex write (`a$b <<- v`) also skips the frame: R fetches its
/// root from the enclosing frames, not the body's own `a`.
pub(crate) fn nested_superassignment_writes(body: &[Stmt]) -> HashSet<String> {
    let mut writes = SuperassignmentWrites::default();
    let mut formals = InterveningFormals::default();
    let _ = walk_stmts(
        body,
        Walk::ALL,
        |node: AstNode<'_>, depth: usize| -> ControlFlow<(), Descend> {
            if depth == 0
                && let AstNode::Expr(Expr::Call { func, args, .. }) = node
                && ident_name(func).is_some_and(|name| {
                    let name = crate::semantic_lists::bare_name(name);
                    name == "local" || crate::semantic_lists::is_testthat_block_verb(name)
                })
            {
                for argument in args {
                    writes
                        .names
                        .extend(superassignment_writes_in_expr(&argument.value).names);
                }
            }
            let direct_write = depth == 0
                && matches!(
                    node,
                    AstNode::Expr(Expr::BinOp {
                        op: BinOpKind::SuperAssign,
                        ..
                    })
                );
            if direct_write {
                return ControlFlow::Continue(Descend::Into);
            }
            ControlFlow::Continue(formals.visit(node, depth, &mut writes))
        },
    );
    writes.names
}
