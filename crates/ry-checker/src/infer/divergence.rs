//! Whether statements and expressions provably leave the enclosing flow.

use super::*;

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
        self.block_diverges_with_visited(stmts, &mut HashSet::new(), DivergenceView::Full)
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
        self.block_diverges_with_visited(stmts, &mut HashSet::new(), DivergenceView::ReturnBlind)
    }

    fn block_diverges_with_visited(
        &self,
        stmts: &[Stmt],
        visited: &mut HashSet<String>,
        view: DivergenceView,
    ) -> bool {
        stmts
            .iter()
            .any(|statement| self.stmt_diverges(statement, visited, view))
    }

    fn stmt_diverges(
        &self,
        statement: &Stmt,
        visited: &mut HashSet<String>,
        view: DivergenceView,
    ) -> bool {
        // Recurses once per `else if` arm and per nesting level.
        ry_core::stack::grow(|| self.stmt_diverges_inner(statement, visited, view))
    }

    fn stmt_diverges_inner(
        &self,
        statement: &Stmt,
        visited: &mut HashSet<String>,
        view: DivergenceView,
    ) -> bool {
        match statement {
            Stmt::Return { .. } => true,
            Stmt::Expr(expression) => self.expr_diverges(expression, visited, view),
            Stmt::If { then, else_, .. } => else_.as_ref().is_some_and(|else_| {
                self.block_diverges_with_visited(then, visited, view)
                    && self.block_diverges_with_visited(else_, visited, view)
            }),
            _ => false,
        }
    }

    pub(super) fn expr_diverges(
        &self,
        expression: &Expr,
        visited: &mut HashSet<String>,
        view: DivergenceView,
    ) -> bool {
        ry_core::stack::grow(|| self.expr_diverges_inner(expression, visited, view))
    }

    fn expr_diverges_inner(
        &self,
        expression: &Expr,
        visited: &mut HashSet<String>,
        view: DivergenceView,
    ) -> bool {
        match expression {
            Expr::Call { func, .. } => {
                let Some(name) = ident_name(func) else {
                    return false;
                };
                if name == "return" || crate::semantic_lists::bare_name(name) == "return" {
                    return view.recognizes_return();
                }
                if name == "UseMethod" || crate::semantic_lists::bare_name(name) == "UseMethod" {
                    return true;
                }
                if self
                    .resolve_typeshed_sig(name)
                    .is_some_and(|signature| signature.no_return)
                {
                    return true;
                }
                // A collected helper whose body itself diverges is a known
                // never-returning function. The visited set keeps recursive
                // helpers conservative rather than recursing forever. The
                // body is judged return-blind whatever the caller's view:
                // its `return` exits the callee, and the call's caller
                // continues past the call site.
                if !visited.insert(name.to_string()) {
                    return false;
                }
                let diverges = self
                    .fn_table
                    .functions
                    .live_named(name)
                    .is_some_and(|function| {
                        self.block_diverges_with_visited(
                            &function.body,
                            visited,
                            DivergenceView::ReturnBlind,
                        )
                    });
                visited.remove(name);
                diverges
            }
            Expr::Block { body, .. } => self.block_diverges_with_visited(body, visited, view),
            Expr::If { then, else_, .. } => else_.as_ref().is_some_and(|else_| {
                self.expr_diverges(then, visited, view) && self.expr_diverges(else_, visited, view)
            }),
            _ => false,
        }
    }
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
