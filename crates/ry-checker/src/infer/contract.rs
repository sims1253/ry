//! Call contracts: what a call reveals through a project or local definition
//! whose body returns a bare formal or unconditionally forces a formal under a
//! base operation before any rebinding or control flow (#646, #989).
//!
//! A contract is derived from the literal's syntax alone and travels with its
//! definition (`UserFn::contract` and `CallerVisibleSignature`), so a call uses
//! it only through the selected call head, never through a fresh name lookup.
//! R evaluates braces, parentheses, `return`, assignment, and every operator
//! through ordinary bindings, so `ContractSyntax` records every base symbol the
//! derived contract relies on, and `resolve_call_head` verifies that each one
//! resolves to `base` in the definition's lexical environment.

use super::callee::CallHead;
use super::*;

/// Base syntax bindings a [`CallContract`] relies on in addition to its
/// demand operators (`$` / arithmetic).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ContractSyntax {
    /// Body, return argument, assignment value, or operand may be wrapped in
    /// `{ ... }` or `( ... )`.
    pub(crate) braces_or_parens: bool,
    /// Contract traverses an explicit `return(...)` call.
    pub(crate) return_call: bool,
    /// Contract traverses a `<-` or `->` assignment.
    pub(crate) assign_arrow: bool,
    /// Contract traverses an `=` assignment.
    pub(crate) assign_equals: bool,
}

/// The fact a call to one definition carries for the actual bound to `formal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallContract {
    /// The body returns the formal unchanged: the call returns its actual.
    Identity {
        formal: usize,
        syntax: ContractSyntax,
    },
    /// Straight-line execution forces the formal under a base operation beside
    /// inert literals before any rebinding or control flow, which errors unless
    /// the formal's value can take part.
    Demand {
        formal: usize,
        demand: Demand,
        /// The body's arithmetic operator, also for `df$value * 2`.
        arithmetic: Option<BinOpKind>,
        syntax: ContractSyntax,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Demand {
    /// An arithmetic operand beside a numeric or logical literal.
    ArithmeticOperand,
    /// The receiver of `$`.
    DollarReceiver,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StraightLineBinding {
    NumericOrLogicalLiteral,
    Formal(usize),
    Other,
}

enum DeriveStep {
    Found(CallContract),
    Continue,
    Stop,
}

fn is_contract_syntax_or_op(name: &str) -> bool {
    matches!(
        name,
        "{" | "(" | "return" | "<-" | "=" | "$" | "+" | "-" | "*" | "/" | "^" | "%%" | "%/%"
    )
}

fn resolve_formal(
    expr: &Expr,
    params: &[Param],
    locals: &FxMap<&str, StraightLineBinding>,
) -> Option<usize> {
    let Expr::Ident { name, .. } = expr else {
        return None;
    };
    let semantic = semantic_argument_name(name);
    if semantic == "..." {
        return None;
    }
    if let Some(binding) = locals.get(semantic) {
        return match binding {
            StraightLineBinding::Formal(formal) => Some(*formal),
            StraightLineBinding::NumericOrLogicalLiteral | StraightLineBinding::Other => None,
        };
    }
    params
        .iter()
        .position(|param| semantic_argument_name(&param.name) == semantic)
}

fn is_numeric_or_logical_literal(expr: &Expr, locals: &FxMap<&str, StraightLineBinding>) -> bool {
    match expr {
        Expr::Integer(..) | Expr::Double(..) | Expr::Logical(..) => true,
        Expr::Ident { name, .. } => {
            locals.get(semantic_argument_name(name))
                == Some(&StraightLineBinding::NumericOrLogicalLiteral)
        }
        _ => false,
    }
}

fn is_inert_literal(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Logical(..)
            | Expr::Integer(..)
            | Expr::Double(..)
            | Expr::String(..)
            | Expr::Null(_)
            | Expr::Na(..)
    )
}

fn extract_demand(
    expr: &Expr,
    params: &[Param],
    locals: &FxMap<&str, StraightLineBinding>,
    syntax: &mut ContractSyntax,
) -> Option<(usize, Demand, Option<BinOpKind>)> {
    let receiver = |expr: &Expr, syntax: &mut ContractSyntax| match expr {
        Expr::Index {
            base,
            kind: IndexKind::Dollar,
            span,
            ..
        } => {
            let formal = resolve_formal(base, params, locals)?;
            if span_of(base).start != span.start {
                syntax.braces_or_parens = true;
            }
            Some(formal)
        }
        _ => None,
    };
    if let Some(formal) = receiver(expr, syntax) {
        return Some((formal, Demand::DollarReceiver, None));
    }
    let Expr::BinOp { op, lhs, rhs, span } = expr else {
        return None;
    };
    if !op.is_arithmetic() {
        return None;
    }
    let mut local_syntax = *syntax;
    if span_of(lhs).start != span.start || span_of(rhs).end != span.end {
        local_syntax.braces_or_parens = true;
    }
    let operand = |expr: &Expr, syntax: &mut ContractSyntax| {
        resolve_formal(expr, params, locals)
            .map(|formal| (formal, Demand::ArithmeticOperand))
            .or_else(|| receiver(expr, syntax).map(|formal| (formal, Demand::DollarReceiver)))
    };
    let (formal, demand) = match (
        operand(lhs, &mut local_syntax),
        operand(rhs, &mut local_syntax),
    ) {
        (Some(demanded), None) if is_numeric_or_logical_literal(rhs, locals) => demanded,
        (None, Some(demanded)) if is_numeric_or_logical_literal(lhs, locals) => demanded,
        _ => return None,
    };
    *syntax = local_syntax;
    Some((formal, demand, Some(*op)))
}

fn return_call_value(expr: &Expr) -> Option<&Expr> {
    let Expr::Call { func, args, .. } = expr else {
        return None;
    };
    let Expr::Ident { name, .. } = func.as_ref() else {
        return None;
    };
    if semantic_argument_name(name) != "return" || args.len() != 1 {
        return None;
    }
    let arg = &args[0];
    if arg.name.as_deref().is_some_and(|n| n != "value") || matches!(arg.value, Expr::Missing(_)) {
        return None;
    }
    Some(&arg.value)
}

enum AssignOp {
    Arrow,
    Equals,
}

/// Skip leading R whitespace and `#...\n` line comments.
fn skip_r_trivia(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix('#') {
            match rest.find('\n') {
                Some(nl) => text = &rest[nl + 1..],
                None => return "",
            }
        } else {
            return text;
        }
    }
}

/// Identify the exact assignment operator between `target` and `value` in
/// `source`, rejecting non-base operators such as `:=` (which lowering also
/// represents as `Stmt::Assign`) and rejecting wrapped assignment targets such
/// as `(y) <- x` (which invoke replacement functions like `` `(<-` ``).
fn assign_operator_in_source(
    source: &str,
    stmt_span: Span,
    target: &Expr,
    value: &Expr,
) -> Option<AssignOp> {
    let t = span_of(target);
    let v = span_of(value);
    if t.end <= v.start {
        if t.start != stmt_span.start {
            return None;
        }
        let between = source.get(t.end..v.start)?;
        let rest = skip_r_trivia(between);
        if let Some(after) = rest.strip_prefix("<-") {
            let tail = skip_r_trivia(after);
            let only_wrappers = tail
                .chars()
                .all(|c| matches!(c, '(' | '{' | ' ' | '\t' | '\n' | '\r'));
            only_wrappers.then_some(AssignOp::Arrow)
        } else if let Some(after) = rest.strip_prefix('=') {
            if after.starts_with('=') {
                return None;
            }
            let tail = skip_r_trivia(after);
            let only_wrappers = tail
                .chars()
                .all(|c| matches!(c, '(' | '{' | ' ' | '\t' | '\n' | '\r'));
            only_wrappers.then_some(AssignOp::Equals)
        } else {
            None
        }
    } else if v.end <= t.start {
        if t.end != stmt_span.end {
            return None;
        }
        let between = source.get(v.end..t.start)?;
        let rest = skip_r_trivia(between);
        let rest = skip_r_trivia(rest.trim_start_matches([')', '}']));
        if let Some(after) = rest.strip_prefix("->") {
            if after.starts_with('>') {
                return None;
            }
            let tail = skip_r_trivia(after);
            tail.is_empty().then_some(AssignOp::Arrow)
        } else {
            None
        }
    } else {
        None
    }
}

fn derive_from_stmts<'a>(
    stmts: &'a [Stmt],
    is_tail_block: bool,
    params: &[Param],
    source: &str,
    locals: &mut FxMap<&'a str, StraightLineBinding>,
    syntax: &mut ContractSyntax,
) -> DeriveStep {
    for (idx, stmt) in stmts.iter().enumerate() {
        let is_last = is_tail_block && idx + 1 == stmts.len();
        match stmt {
            Stmt::Assign {
                target,
                value,
                span: stmt_span,
            } => {
                let Expr::Ident { name, .. } = target else {
                    return DeriveStep::Stop;
                };
                let target_sem = semantic_argument_name(name);
                if is_contract_syntax_or_op(target_sem) {
                    return DeriveStep::Stop;
                }
                match assign_operator_in_source(source, *stmt_span, target, value) {
                    Some(AssignOp::Arrow) => syntax.assign_arrow = true,
                    Some(AssignOp::Equals) => syntax.assign_equals = true,
                    None => return DeriveStep::Stop,
                }
                // Lowering drops parentheses/braces around assignment values
                // (e.g. `y <- (x + 1L)`), so prove `{` and `(` are base.
                syntax.braces_or_parens = true;
                if let Some((formal, demand, arithmetic)) =
                    extract_demand(value, params, locals, syntax)
                {
                    return DeriveStep::Found(CallContract::Demand {
                        formal,
                        demand,
                        arithmetic,
                        syntax: *syntax,
                    });
                }
                if is_numeric_or_logical_literal(value, locals) {
                    locals.insert(target_sem, StraightLineBinding::NumericOrLogicalLiteral);
                } else if let Some(formal) = resolve_formal(value, params, locals) {
                    locals.insert(target_sem, StraightLineBinding::Formal(formal));
                    if is_last {
                        return DeriveStep::Found(CallContract::Identity {
                            formal,
                            syntax: *syntax,
                        });
                    }
                } else if is_inert_literal(value) {
                    locals.insert(target_sem, StraightLineBinding::Other);
                } else {
                    return DeriveStep::Stop;
                }
            }
            Stmt::Return {
                value: Some(inner), ..
            } => {
                syntax.return_call = true;
                // Lowering drops parentheses/braces inside `return((...))`.
                syntax.braces_or_parens = true;
                if let Some(formal) = resolve_formal(inner, params, locals) {
                    return DeriveStep::Found(CallContract::Identity {
                        formal,
                        syntax: *syntax,
                    });
                }
                if let Some((formal, demand, arithmetic)) =
                    extract_demand(inner, params, locals, syntax)
                {
                    return DeriveStep::Found(CallContract::Demand {
                        formal,
                        demand,
                        arithmetic,
                        syntax: *syntax,
                    });
                }
                return DeriveStep::Stop;
            }
            Stmt::Expr(expr) => {
                if let Some(inner) = return_call_value(expr) {
                    syntax.return_call = true;
                    // Lowering drops parentheses/braces inside `return((...))`.
                    syntax.braces_or_parens = true;
                    if let Some(formal) = resolve_formal(inner, params, locals) {
                        return DeriveStep::Found(CallContract::Identity {
                            formal,
                            syntax: *syntax,
                        });
                    }
                    if let Some((formal, demand, arithmetic)) =
                        extract_demand(inner, params, locals, syntax)
                    {
                        return DeriveStep::Found(CallContract::Demand {
                            formal,
                            demand,
                            arithmetic,
                            syntax: *syntax,
                        });
                    }
                    return DeriveStep::Stop;
                }
                if let Expr::Block {
                    body: inner_stmts, ..
                } = expr
                {
                    syntax.braces_or_parens = true;
                    match derive_from_stmts(inner_stmts, is_last, params, source, locals, syntax) {
                        DeriveStep::Found(contract) => return DeriveStep::Found(contract),
                        DeriveStep::Continue => continue,
                        DeriveStep::Stop => return DeriveStep::Stop,
                    }
                }
                if let Some((formal, demand, arithmetic)) =
                    extract_demand(expr, params, locals, syntax)
                {
                    return DeriveStep::Found(CallContract::Demand {
                        formal,
                        demand,
                        arithmetic,
                        syntax: *syntax,
                    });
                }
                if is_last && let Some(formal) = resolve_formal(expr, params, locals) {
                    return DeriveStep::Found(CallContract::Identity {
                        formal,
                        syntax: *syntax,
                    });
                }
                if !is_inert_literal(expr) {
                    return DeriveStep::Stop;
                }
            }
            _ => return DeriveStep::Stop,
        }
    }
    DeriveStep::Continue
}

impl CallContract {
    /// The contract of `function(params) body` spanning `span`. Its straight-line
    /// prefix reads no other formal, so no other default is forced before the
    /// contract holds. A call uses the contract only when it supplies the formal,
    /// so the formal's own default never runs either; refusing a default that may
    /// write the formal is belt and braces.
    pub(crate) fn derive(
        params: &[Param],
        body: &[Stmt],
        span: Span,
        source: &str,
    ) -> Option<Self> {
        if body.is_empty() {
            return None;
        }
        let mut syntax = ContractSyntax::default();
        if body.len() > 1 {
            syntax.braces_or_parens = true;
        } else {
            let single_end = match &body[0] {
                Stmt::Expr(expr) => span_of(expr).end,
                Stmt::Assign { span, .. } | Stmt::Return { span, .. } => span.end,
                _ => return None,
            };
            // Lowering drops braces and parentheses but keeps the inner span,
            // so a wrapped body ends inside its parent function span.
            if single_end != span.end {
                syntax.braces_or_parens = true;
            }
        }
        let mut locals: FxMap<&str, StraightLineBinding> = FxMap::default();
        let DeriveStep::Found(contract) =
            derive_from_stmts(body, true, params, source, &mut locals, &mut syntax)
        else {
            return None;
        };
        let writes = crate::collect::default_local_writes(params);
        let formal_masks = contract.required_base_symbols().any(|symbol| {
            params
                .iter()
                .any(|param| semantic_argument_name(&param.name) == symbol)
                || writes.may_write(symbol)
        });
        let name = semantic_argument_name(&params[contract.formal()].name);
        (!formal_masks && !writes.may_write(name)).then_some(contract)
    }

    pub(crate) fn formal(self) -> usize {
        match self {
            Self::Identity { formal, .. } | Self::Demand { formal, .. } => formal,
        }
    }

    pub(crate) fn syntax(self) -> ContractSyntax {
        match self {
            Self::Identity { syntax, .. } | Self::Demand { syntax, .. } => syntax,
        }
    }

    /// Operators the body looks up in the definition's environment.
    pub(crate) fn operators(self) -> impl Iterator<Item = &'static str> {
        let (receiver, arithmetic) = match self {
            Self::Identity { .. } => (false, None),
            Self::Demand {
                demand, arithmetic, ..
            } => (demand == Demand::DollarReceiver, arithmetic),
        };
        receiver
            .then_some("$")
            .into_iter()
            .chain(arithmetic.map(op_symbol))
    }

    /// Every base syntax and operator symbol this contract evaluates in the
    /// definition's environment.
    pub(crate) fn required_base_symbols(self) -> impl Iterator<Item = &'static str> {
        let syntax = self.syntax();
        self.operators()
            .chain(
                syntax
                    .braces_or_parens
                    .then_some(["{", "("])
                    .into_iter()
                    .flatten(),
            )
            .chain(syntax.return_call.then_some("return"))
            .chain(syntax.assign_arrow.then_some("<-"))
            .chain(syntax.assign_equals.then_some("="))
    }
}

impl Checker {
    /// The selected definition's contract and the index of the actual bound
    /// to its formal. Base syntax and operator proofs in the definition's
    /// lexical environment have already been established on `head` before
    /// argument inference (`resolve_call_head`). Methods need no screen: R
    /// dispatches operators only on objects, and a demand is reported only
    /// for an unclassed actual beside a literal.
    fn contract_actual<'h>(
        &self,
        head: &'h CallHead,
        args: &[Arg],
    ) -> Option<(&'h UserFn, CallContract, usize)> {
        let (function, contract) = head.contract()?;
        if args
            .iter()
            .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."))
        {
            return None;
        }
        let parameter = &function.params[contract.formal()];
        if parameter.quoting || parameter.defused {
            return None;
        }
        let names: Vec<&str> = function
            .params
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect();
        let index = match_arguments(&names, args).arg_for_param(contract.formal())?;
        // R forces only the bound actual, but every actual was inferred in
        // the caller's scope, so an effect in another one (`f({v <- "a"},
        // x = v)`) may have changed the bound actual's type although it
        // never runs. Other actuals must be inert: a literal or a bare name.
        let inert = |value: &Expr| {
            matches!(
                value,
                Expr::Logical(..)
                    | Expr::Integer(..)
                    | Expr::Double(..)
                    | Expr::String(..)
                    | Expr::Null(_)
                    | Expr::Na(..)
                    | Expr::Ident { .. }
                    | Expr::Missing(_)
            )
        };
        let others_inert = args
            .iter()
            .enumerate()
            .all(|(position, arg)| position == index || inert(&arg.value));
        (others_inert && !matches!(args[index].value, Expr::Missing(_)))
            .then_some((function, contract, index))
    }

    /// RY092 for an actual the selected definition's body cannot evaluate.
    pub(super) fn check_contract_demand(
        &mut self,
        function_name: &str,
        head: &CallHead,
        args: &[Arg],
        arg_types: &[RType],
        arg_origins: &[Option<crate::value_origin::ValueOrigin>],
    ) {
        let Some((
            function,
            CallContract::Demand {
                formal,
                demand,
                arithmetic,
                ..
            },
            index,
        )) = self.contract_actual(head, args)
        else {
            return;
        };
        let Some(actual) = arg_types.get(index) else {
            return;
        };
        let parameter = &function.params[formal].name;
        let use_ = match (demand, arithmetic) {
            (Demand::ArithmeticOperand, Some(op))
                if !actual.class.is_unknown()
                    && !actual.class.has_known_class()
                    && matches!(actual.mode, Mode::Character | Mode::List | Mode::Function) =>
            {
                format!("an operand of `{}`", op_symbol(op))
            }
            (Demand::DollarReceiver, _)
                if dollar_receiver_is_definitely_atomic(actual)
                    && !dollar_atomic_receiver_may_dispatch(actual) =>
            {
                "the receiver of `$`, which is invalid for atomic vectors".to_string()
            }
            _ => return,
        };
        let mut related = vec![crate::value_origin::user_param_related(
            function,
            formal,
            parameter,
            function_name,
        )];
        if let Some(Some(origin)) = arg_origins.get(index) {
            origin.push_related(&mut related);
        }
        self.emit_related(
            Severity::Error,
            args[index].span,
            "RY092",
            format!(
                "argument `{parameter}` to `{function_name}` is `{}`, but its body uses it as {use_}",
                dollar_receiver_mode_description(actual)
            ),
            related,
        );
    }

    /// The actual's type, when the selected definition returns it unchanged.
    pub(super) fn contract_return(
        &self,
        head: &CallHead,
        args: &[Arg],
        arg_types: &[RType],
    ) -> Option<RType> {
        match self.contract_actual(head, args)? {
            (_, CallContract::Identity { .. }, index) => arg_types.get(index).cloned(),
            _ => None,
        }
    }
}
