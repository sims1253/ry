//! Whether statements and expressions provably leave the enclosing flow.

use super::*;

fn helper_divergence_writes(function: &UserFn) -> crate::collect::WriteSet {
    let mut writes = if function.source_params.iter().any(|p| p.default.is_some()) {
        crate::collect::default_local_writes(&function.source_params)
    } else {
        crate::collect::WriteSet::default()
    };
    for param in &function.params {
        if param.name != "..." {
            writes
                .names
                .insert(semantic_argument_name(&param.name).to_string());
        }
    }
    writes
}

impl Checker {
    /// Whether every path through a statement block stops executing the
    /// surrounding block. This is intentionally syntactic and conservative:
    /// failing to recognize divergence only misses a narrowing opportunity.
    ///
    /// The shared rule-level view ([`DivergenceView::Full`]): a
    /// source-level `return(...)` diverges -- the parser lowers the
    /// keyword to an ordinary call, so it arrives as a `Stmt::Expr`
    /// call and never as a `Stmt::Return` -- on top of `stop()` (its
    /// `no_return` stub), `UseMethod`, and never-returning collected
    /// helpers. The bare `return` match mirrors the walk's own
    /// `Stmt::Expr` treatment of the keyword, which likewise does not
    /// consult scope resolution (a user redefinition shadowing base's
    /// `return` is pathological, and the walk already treats its call
    /// statements as exiting); the `base::`-qualified form is
    /// recognized the way `UseMethod` below already is. `invisible()`
    /// returns a value and does not exit. The journal's continuation
    /// facts use the return-blind
    /// [`Self::block_diverges_for_continuation`].
    pub(super) fn block_diverges(&self, stmts: &[Stmt]) -> bool {
        let mut hit_cycle = false;
        self.block_diverges_with_visited(
            stmts,
            &mut HashSet::new(),
            DivergenceView::Full,
            None,
            &mut hit_cycle,
        )
    }

    pub(crate) fn user_fn_diverges_return_blind(&self, function: &UserFn) -> bool {
        if function.body.is_empty() {
            return false;
        }
        let body_ptr = std::sync::Arc::as_ptr(&function.body).cast::<Stmt>() as usize;
        let can_cache =
            self.executed_attachments.is_empty() && self.selective_attached_bindings.is_empty();
        let eager_attachments_pending = !self.eager_attachments.is_empty() && self.runs_eagerly();
        if can_cache {
            let mut cache = self.fn_diverges_cache.borrow_mut();
            cache.sync(
                std::sync::Arc::as_ptr(&self.fn_table) as usize,
                self.search_path_epoch,
                self.namespace.as_deref(),
                eager_attachments_pending,
            );
            if let Some(&res) = cache.acyclic.get(&body_ptr) {
                return res;
            }
            if let Some(&res) = cache.root.get(&body_ptr) {
                return res;
            }
        }
        let mut writes = helper_divergence_writes(function);
        let mut visited = HashSet::new();
        let mut hit_cycle = false;
        let diverges = self.block_diverges_with_visited(
            &function.body,
            &mut visited,
            DivergenceView::ReturnBlind,
            Some(&mut writes),
            &mut hit_cycle,
        );
        if can_cache {
            let mut cache = self.fn_diverges_cache.borrow_mut();
            cache.sync(
                std::sync::Arc::as_ptr(&self.fn_table) as usize,
                self.search_path_epoch,
                self.namespace.as_deref(),
                eager_attachments_pending,
            );
            if !hit_cycle {
                cache.acyclic.insert(body_ptr, diverges);
            } else {
                cache.root.insert(body_ptr, diverges);
            }
        }
        diverges
    }

    /// Single-expression entry for the [`DivergenceView::Full`] view
    /// (RY108's expression-position `if` arms: `lim <- if (missing(p))
    /// return(...)`); the statement-list entry is
    /// [`Self::block_diverges`].
    pub(super) fn expr_diverges_full(&self, expression: &Expr) -> bool {
        self.expr_diverges(expression, &mut HashSet::new(), DivergenceView::Full)
    }

    /// The return-blind divergence view the journal's continuation
    /// facts consume; see [`DivergenceView`] for the pinned behavior
    /// this preserves.
    pub(super) fn block_diverges_for_continuation(&self, stmts: &[Stmt]) -> bool {
        let mut hit_cycle = false;
        self.block_diverges_with_visited(
            stmts,
            &mut HashSet::new(),
            DivergenceView::ReturnBlind,
            None,
            &mut hit_cycle,
        )
    }

    fn block_diverges_with_visited(
        &self,
        stmts: &[Stmt],
        visited: &mut HashSet<String>,
        view: DivergenceView,
        helper_writes: Option<&mut crate::collect::WriteSet>,
        hit_cycle: &mut bool,
    ) -> bool {
        ry_core::stack::grow(|| {
            self.block_diverges_depth(stmts, visited, view, helper_writes, 1, hit_cycle)
        })
    }

    fn block_diverges_depth(
        &self,
        stmts: &[Stmt],
        visited: &mut HashSet<String>,
        view: DivergenceView,
        mut helper_writes: Option<&mut crate::collect::WriteSet>,
        depth: usize,
        hit_cycle: &mut bool,
    ) -> bool {
        for statement in stmts {
            if self.stmt_diverges_depth(
                statement,
                visited,
                view,
                helper_writes.as_deref_mut(),
                depth,
                hit_cycle,
            ) {
                return true;
            }
            if let Some(writes) = helper_writes.as_deref_mut() {
                if stmt_may_return(statement) {
                    return false;
                }
                writes.extend(crate::collect::frame_writes(
                    &[],
                    std::slice::from_ref(statement),
                ));
            }
        }
        false
    }

    fn stmt_diverges_depth(
        &self,
        statement: &Stmt,
        visited: &mut HashSet<String>,
        view: DivergenceView,
        helper_writes: Option<&mut crate::collect::WriteSet>,
        depth: usize,
        hit_cycle: &mut bool,
    ) -> bool {
        // Recurses once per `else if` arm and per nesting level.
        match statement {
            Stmt::Return { .. } => true,
            Stmt::For { .. } | Stmt::While { .. } | Stmt::FunctionDef { .. } => false,
            _ => ry_core::stack::grow_depth(depth, || {
                self.stmt_diverges_inner(
                    statement,
                    visited,
                    view,
                    helper_writes,
                    depth + 1,
                    hit_cycle,
                )
            }),
        }
    }

    fn stmt_diverges_inner(
        &self,
        statement: &Stmt,
        visited: &mut HashSet<String>,
        view: DivergenceView,
        helper_writes: Option<&mut crate::collect::WriteSet>,
        depth: usize,
        hit_cycle: &mut bool,
    ) -> bool {
        match statement {
            Stmt::Return { .. } => true,
            Stmt::Expr(expression)
            | Stmt::Assign {
                value: expression, ..
            } => self.expr_diverges_depth(
                expression,
                visited,
                view,
                helper_writes.as_deref(),
                depth,
                hit_cycle,
            ),
            Stmt::If { then, else_, .. } => {
                else_.as_ref().is_some_and(|else_| match helper_writes {
                    Some(writes) => {
                        let mut then_writes = writes.clone();
                        let mut else_writes = writes.clone();
                        self.block_diverges_depth(
                            then,
                            visited,
                            view,
                            Some(&mut then_writes),
                            depth,
                            hit_cycle,
                        ) && self.block_diverges_depth(
                            else_,
                            visited,
                            view,
                            Some(&mut else_writes),
                            depth,
                            hit_cycle,
                        )
                    }
                    None => {
                        self.block_diverges_depth(then, visited, view, None, depth, hit_cycle)
                            && self
                                .block_diverges_depth(else_, visited, view, None, depth, hit_cycle)
                    }
                })
            }
            _ => false,
        }
    }

    pub(super) fn expr_diverges(
        &self,
        expression: &Expr,
        visited: &mut HashSet<String>,
        view: DivergenceView,
    ) -> bool {
        let mut hit_cycle = false;
        ry_core::stack::grow(|| {
            self.expr_diverges_depth(expression, visited, view, None, 1, &mut hit_cycle)
        })
    }

    fn expr_diverges_depth(
        &self,
        expression: &Expr,
        visited: &mut HashSet<String>,
        view: DivergenceView,
        helper_writes: Option<&crate::collect::WriteSet>,
        depth: usize,
        hit_cycle: &mut bool,
    ) -> bool {
        match expression {
            Expr::Logical(..)
            | Expr::Integer(..)
            | Expr::Double(..)
            | Expr::String(..)
            | Expr::Null(..)
            | Expr::Na(..)
            | Expr::Ident { .. }
            | Expr::Function { .. }
            | Expr::Unknown(_)
            | Expr::Missing(_) => false,
            _ => ry_core::stack::grow_depth(depth, || {
                self.expr_diverges_inner(
                    expression,
                    visited,
                    view,
                    helper_writes,
                    depth + 1,
                    hit_cycle,
                )
            }),
        }
    }

    fn expr_diverges_inner(
        &self,
        expression: &Expr,
        visited: &mut HashSet<String>,
        view: DivergenceView,
        helper_writes: Option<&crate::collect::WriteSet>,
        depth: usize,
        hit_cycle: &mut bool,
    ) -> bool {
        match expression {
            Expr::Call { func, .. } => {
                self.call_head_diverges(func, visited, view, helper_writes, hit_cycle)
            }
            Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                rhs,
                ..
            } => self.expr_diverges_depth(rhs, visited, view, helper_writes, depth, hit_cycle),
            Expr::BinOp {
                op:
                    op @ (BinOpKind::PipeForward
                    | BinOpKind::PipeNative
                    | BinOpKind::PipeTee
                    | BinOpKind::PipeAssign),
                lhs,
                rhs,
                ..
            } => {
                // A leading-dot magrittr chain (`. %>% stop()`) builds a
                // function value without executing its RHS; never treat it as
                // diverging. Only the executed RHS establishes divergence
                // (a quoting RHS like `stop("bad") |> quote()` never forces
                // the LHS).
                if matches!(
                    op,
                    BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
                ) && is_leading_dot_pipe_lhs(lhs)
                {
                    return false;
                }
                self.expr_diverges_depth(rhs, visited, view, helper_writes, depth, hit_cycle)
                    || (matches!(
                        op,
                        BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
                    ) && matches!(rhs.as_ref(), Expr::Ident { name, .. } if name != ".")
                        && self.call_head_diverges(rhs, visited, view, helper_writes, hit_cycle))
            }
            Expr::Block { body, .. } => match helper_writes {
                Some(writes) => {
                    let mut block_writes = writes.clone();
                    self.block_diverges_depth(
                        body,
                        visited,
                        view,
                        Some(&mut block_writes),
                        depth,
                        hit_cycle,
                    )
                }
                None => self.block_diverges_depth(body, visited, view, None, depth, hit_cycle),
            },
            Expr::If { then, else_, .. } => else_.as_ref().is_some_and(|else_| {
                self.expr_diverges_depth(then, visited, view, helper_writes, depth, hit_cycle)
                    && self.expr_diverges_depth(
                        else_,
                        visited,
                        view,
                        helper_writes,
                        depth,
                        hit_cycle,
                    )
            }),
            _ => false,
        }
    }

    fn call_head_diverges(
        &self,
        func: &Expr,
        visited: &mut HashSet<String>,
        view: DivergenceView,
        helper_writes: Option<&crate::collect::WriteSet>,
        hit_cycle: &mut bool,
    ) -> bool {
        let Some(parsed) = parse_call_head(func) else {
            return false;
        };
        let member = parsed.callee.member();
        if let Callee::Bare(decoded) = parsed.callee {
            let shadowed = match helper_writes {
                Some(writes) => writes.may_write(decoded),
                None => self.shadowed_diverging_call_heads.contains(&span_of(func)),
            };
            if shadowed {
                return false;
            }
        }
        if member == "return"
            && matches!(
                parsed.callee,
                Callee::Bare(_)
                    | Callee::Qualified {
                        package: "base",
                        ..
                    }
            )
        {
            return view.recognizes_return();
        }
        if member == "UseMethod"
            && matches!(
                parsed.callee,
                Callee::Bare(_)
                    | Callee::Qualified {
                        package: "base",
                        ..
                    }
            )
        {
            return true;
        }
        // Check a selected project definition before falling back to a stub,
        // matching R's lookup order so a project-defined `stop()` shadows
        // `base::stop` instead of inheriting its `no_return` stub (#1000).
        // The visited set keeps recursive helpers conservative rather than
        // recursing forever, and the body is judged return-blind because its
        // `return` exits only the callee.
        if let Some(function) = self
            .fn_table
            .functions
            .select_in(parsed.callee, self.namespace.as_deref())
        {
            if visited.contains(member) {
                *hit_cycle = true;
                return false;
            }
            if function.body.is_empty() {
                return false;
            }
            let body_ptr = std::sync::Arc::as_ptr(&function.body).cast::<Stmt>() as usize;
            let visited_was_empty = visited.is_empty();
            let can_cache =
                self.executed_attachments.is_empty() && self.selective_attached_bindings.is_empty();
            let eager_attachments_pending =
                !self.eager_attachments.is_empty() && self.runs_eagerly();
            if can_cache {
                let mut cache = self.fn_diverges_cache.borrow_mut();
                cache.sync(
                    std::sync::Arc::as_ptr(&self.fn_table) as usize,
                    self.search_path_epoch,
                    self.namespace.as_deref(),
                    eager_attachments_pending,
                );
                if let Some(&res) = cache.acyclic.get(&body_ptr) {
                    return res;
                }
                if visited_was_empty && let Some(&res) = cache.root.get(&body_ptr) {
                    return res;
                }
            }
            visited.insert(member.to_string());
            let mut writes = helper_divergence_writes(function);
            let mut local_hit_cycle = false;
            let diverges = self.block_diverges_with_visited(
                &function.body,
                visited,
                DivergenceView::ReturnBlind,
                Some(&mut writes),
                &mut local_hit_cycle,
            );
            visited.remove(member);
            if local_hit_cycle {
                *hit_cycle = true;
            }
            if can_cache {
                let mut cache = self.fn_diverges_cache.borrow_mut();
                cache.sync(
                    std::sync::Arc::as_ptr(&self.fn_table) as usize,
                    self.search_path_epoch,
                    self.namespace.as_deref(),
                    eager_attachments_pending,
                );
                if !local_hit_cycle {
                    cache.acyclic.insert(body_ptr, diverges);
                } else if visited_was_empty {
                    cache.root.insert(body_ptr, diverges);
                }
            }
            return diverges;
        }
        self.resolve_typeshed_sig_for_head(&parsed)
            .is_some_and(|signature| signature.no_return)
    }

    /// Record `span_of(func)` when `func` is a bare call head whose live
    /// binding in `scope` shadows an unshadowed `stop()`/`return`/project
    /// diverging callee at call-head evaluation time (#1000).
    pub(super) fn record_shadowed_diverging_call_head(&mut self, func: &Expr, scope: &Scope) {
        let Some(parsed) = parse_call_head(func) else {
            return;
        };
        let Callee::Bare(decoded) = parsed.callee else {
            return;
        };
        let project_def = self
            .fn_table
            .functions
            .select_in(parsed.callee, self.namespace.as_deref())
            .map(|function| (function.source_path.as_str(), function.definition_span));
        let shadows = |name: &str| {
            if scope.is_lexical_function(name) {
                return true;
            }
            let Some(ty) = scope.get(name) else {
                return false;
            };
            if !ty.mode.may_be_function() {
                return false;
            }
            match project_def {
                Some((def_path, def_span)) => {
                    !(def_path == self.path && scope.lexical_definition(name) == Some(def_span))
                }
                None => true,
            }
        };
        let is_shadowed = shadows(parsed.raw_name)
            || (decoded != parsed.raw_name && shadows(decoded))
            || (decoded == parsed.raw_name
                && scope.has_quoted_bindings()
                && crate::infer::with_quoted(b'`', decoded, shadows));
        if is_shadowed {
            self.shadowed_diverging_call_heads.insert(span_of(func));
        }
    }

    /// When evaluating a live call head inside a guarded `if` arm, return
    /// the subset of enclosing guard-narrowed names that still carry `NULL`
    /// in `scope` if no stub, project function, or local binding is visible
    /// for `func` (#971, #1000). Evaluated at call-head time before arguments
    /// or enclosing assignment targets are written, so arm-local definitions,
    /// sibling branches, dead arms (`if (FALSE)`), and inner non-NULL guards
    /// are all judged against the exact scope reaching the call.
    pub(super) fn unseen_call_exit_nulls(&self, func: &Expr, scope: &Scope) -> Vec<String> {
        if self.in_dead_arm
            || self.guarded_null_names.is_empty()
            || !self.call_head_is_unseen(func, scope)
        {
            return Vec::new();
        }
        let mut out = Vec::new();
        for name in &self.guarded_null_names {
            if !out.contains(name) && scope.get(name.as_str()).is_some_and(type_carries_null) {
                out.push(name.clone());
            }
        }
        out
    }

    /// Resolve a call head the same way call sites do (`Callee::parse` +
    /// `select_in`, decoded backtick/string names, and live local bindings)
    /// and report whether no stub, project function, or local non-parameter
    /// binding is visible for it. A formal parameter (`on_err`) is an opaque
    /// caller-supplied callback whose body is unknown (#1014), so it counts
    /// as unseen until overwritten by a local binding.
    fn call_head_is_unseen(&self, func: &Expr, scope: &Scope) -> bool {
        let Some(parsed) = parse_call_head(func) else {
            return false;
        };
        if let Callee::Bare(decoded) = parsed.callee
            && scope_has_decoded_callable_parameter(scope, parsed.raw_name, decoded)
        {
            return true;
        }
        if self.resolve_typeshed_sig_for_head(&parsed).is_some()
            || self
                .fn_table
                .functions
                .select_in(parsed.callee, self.namespace.as_deref())
                .is_some()
        {
            return false;
        }
        match parsed.callee {
            Callee::Bare(decoded) => !scope_has_decoded_binding(scope, parsed.raw_name, decoded),
            Callee::Qualified { .. } => true,
        }
    }

    fn resolve_typeshed_sig_for_head<'s>(
        &'s self,
        parsed: &ParsedCallHead<'_>,
    ) -> Option<&'s FunctionSig> {
        match parsed.callee {
            Callee::Bare(decoded) => self.resolve_typeshed_sig_ref(decoded),
            Callee::Qualified { package, member } => {
                if parsed.raw_matches_decoded {
                    self.resolve_typeshed_sig_ref(parsed.raw_name)
                } else {
                    self.resolve_typeshed_sig_ref(&format!("{package}::{member}"))
                }
            }
        }
    }
}

struct ParsedCallHead<'a> {
    raw_name: &'a str,
    callee: Callee<'a>,
    raw_matches_decoded: bool,
}

fn parse_call_head(func: &Expr) -> Option<ParsedCallHead<'_>> {
    let (raw_name, is_string) = match func {
        Expr::Ident { name, .. } => (name.as_str(), false),
        Expr::String(name, _) => (name.as_str(), true),
        _ => return None,
    };
    if is_string {
        return Some(ParsedCallHead {
            raw_name,
            callee: Callee::Bare(raw_name),
            raw_matches_decoded: true,
        });
    }
    // A single backtick-quoted bare identifier (e.g. `` `helper` `` or
    // `` `a::b` ``) is a bare name, not a namespace-qualified call.
    let single_backticked_bare = raw_name.len() >= 2
        && raw_name.starts_with('`')
        && raw_name.ends_with('`')
        && !raw_name[1..raw_name.len() - 1].contains('`');
    let parsed = if single_backticked_bare {
        Callee::Bare(raw_name)
    } else {
        Callee::parse(raw_name)
    };
    match parsed {
        Callee::Bare(bare) => {
            let decoded = semantic_argument_name(bare);
            Some(ParsedCallHead {
                raw_name: bare,
                callee: Callee::Bare(decoded),
                raw_matches_decoded: decoded == bare,
            })
        }
        Callee::Qualified { package, member } => {
            let pkg = semantic_argument_name(package);
            let mem = semantic_argument_name(member);
            Some(ParsedCallHead {
                raw_name,
                callee: Callee::Qualified {
                    package: pkg,
                    member: mem,
                },
                raw_matches_decoded: pkg == package && mem == member,
            })
        }
    }
}

fn is_leading_dot_pipe_lhs(mut expr: &Expr) -> bool {
    loop {
        match expr {
            Expr::Ident { name, .. } => return name == ".",
            Expr::BinOp {
                op: BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign,
                lhs,
                ..
            } => expr = lhs,
            _ => return false,
        }
    }
}

/// Whether `statement` contains a reachable `return` in the current function
/// frame (excluding nested function literals). Used inside collected-helper
/// divergence analysis so an early `return()` before a later `stop()` keeps
/// the helper from being treated as an unconditional exit (#1000).
fn stmt_may_return(statement: &Stmt) -> bool {
    use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
    use std::ops::ControlFlow;
    let policy = Walk {
        fn_bodies: false,
        ..Walk::ALL
    };
    walk_stmts(
        std::slice::from_ref(statement),
        policy,
        |node, _| match node {
            AstNode::Stmt(Stmt::Return { .. }) => ControlFlow::Break(()),
            AstNode::Expr(Expr::Call { func, .. })
                if parse_call_head(func).is_some_and(|parsed| {
                    parsed.callee.member() == "return"
                        && matches!(
                            parsed.callee,
                            Callee::Bare(_)
                                | Callee::Qualified {
                                    package: "base",
                                    ..
                                }
                        )
                }) =>
            {
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(Descend::Into),
        },
    )
    .is_break()
}

/// Whether `ty` is pure `NULL` or a union containing a `NULL` member.
pub(super) fn type_carries_null(ty: &RType) -> bool {
    match ty.mode {
        Mode::Null => true,
        Mode::Union => ty
            .members
            .as_ref()
            .is_some_and(|members| members.iter().any(|member| member.mode == Mode::Null)),
        _ => false,
    }
}

fn scope_has_decoded_binding(scope: &Scope, raw: &str, decoded: &str) -> bool {
    scope.get(raw).is_some()
        || (decoded != raw && scope.get(decoded).is_some())
        || (decoded == raw && scope.get(&format!("`{decoded}`")).is_some())
}

fn scope_has_decoded_callable_parameter(scope: &Scope, raw: &str, decoded: &str) -> bool {
    let local_fn = scope.lexical_definition(raw).is_some()
        || (decoded != raw && scope.lexical_definition(decoded).is_some())
        || (decoded == raw && scope.lexical_definition(&format!("`{decoded}`")).is_some());
    if local_fn {
        return false;
    }
    let is_callable_param = |name: &str| {
        scope.is_parameter(name) && scope.get(name).is_none_or(|ty| ty.mode.may_be_function())
    };
    is_callable_param(raw)
        || (decoded != raw && is_callable_param(decoded))
        || (decoded == raw && is_callable_param(&format!("`{decoded}`")))
}

/// Whether a divergence query treats a source-level `return(...)` call
/// as an exit.
///
/// The parser lowers the `return` keyword to an ordinary call (parsed
/// trees carry no `Stmt::Return`), so recognizing the most idiomatic R
/// reject-guard -- `if (!(G)) return(NULL)` -- means matching that call
/// shape in [`Checker::expr_diverges`]. Two consumers must NOT
/// recognize it:
///
/// * the journal's continuation facts: doing so would flow the
///   else-branch narrowing of pre-existing guards into continuations.
///   The one exception is the exact null-guard and length-bound
///   refinement ([`union_guard_continuation_refinement`], issues #362,
///   #692 and #838), which a project `return` binding disables; and
/// * callee bodies reached through the collected-helper recursion:
///   `return` exits the *callee*, and its caller continues past the
///   call site.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DivergenceView {
    /// The queried statements are the analyzed function's own control
    /// flow: `return(...)` diverges, on top of `stop()` (its
    /// `no_return` stub), `UseMethod`, and never-returning collected
    /// helpers.
    Full,
    /// `return(...)` stays unrecognized; only the stub- and
    /// helper-provable exits apply.
    ReturnBlind,
}

impl DivergenceView {
    fn recognizes_return(self) -> bool {
        matches!(self, DivergenceView::Full)
    }
}
