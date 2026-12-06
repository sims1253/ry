//! Lowering the tree-sitter CST into the ry AST.

use super::*;

impl RParser {
    pub(super) fn lower_stmt(&self, n: Node, src: &str) -> Option<Stmt> {
        // Lowering recurses once per `else if` arm and per nesting level.
        crate::stack::grow(|| self.lower_stmt_inner(n, src))
    }

    fn lower_stmt_inner(&self, n: Node, src: &str) -> Option<Stmt> {
        match n.kind() {
            "binary_operator" => {
                if let Some(b) = self.try_lower_assign(n, src) {
                    return Some(b);
                }
                Some(Stmt::Expr(self.lower_binary(n, src)?))
            }
            "call" => Some(Stmt::Expr(self.lower_call(n, src)?)),
            // These control-flow keywords have no dedicated compact-AST
            // statement variants. Preserve them as identifiers so checker
            // flow analyses can recognize their terminating effect.
            "break" | "next" => Some(Stmt::Expr(Expr::Ident {
                name: n.kind().to_string(),
                span: self.span(n),
            })),
            "identifier" => Some(Stmt::Expr(Expr::Ident {
                name: text(n, src)?,
                span: self.span(n),
            })),
            "if_statement" => self.lower_if(n, src),
            "for_statement" => self.lower_for(n, src),
            "while_statement" => Some(self.lower_while(n, src)),
            "repeat_statement" => Some(self.lower_repeat(n, src)),
            "braced_expression" => Some(self.lower_braced_as_stmt(n, src)),
            "function_definition" => self.lower_function_def_as_stmt(n, src),
            _ => {
                // Fallback: any expression node (string, integer, float,
                // na, null, true, false, subset, etc.) appearing in
                // statement position is wrapped as a bare expression
                // statement. Without this, function-body trailing
                // expressions like `function() "hello"` would be silently
                // dropped, breaking return-type inference.
                if let Some(e) = self.lower_expr(n, src) {
                    Some(Stmt::Expr(e))
                } else {
                    tracing::trace!(kind = n.kind(), "unhandled top-level stmt");
                    None
                }
            }
        }
    }

    fn try_lower_assign(&self, n: Node, src: &str) -> Option<Stmt> {
        let op_node = n.child_by_field_name("operator")?;
        let op_text = text(op_node, src)?;
        // tree-sitter-r emits the super-assignment operator as the token
        // `<<-`, not `<<`. Matching `<<` silently fails for every
        // super-assignment and lets it fall through to `lower_binary`,
        // which mis-lowers it.
        if !matches!(op_text.as_str(), "<-" | "<<-" | "=" | "->" | "->>" | ":=") {
            return None;
        }
        let lhs = n.child_by_field_name("lhs")?;
        let rhs = n.child_by_field_name("rhs")?;
        if op_text == ":=" && lhs.kind() != "identifier" {
            return None;
        }
        let (target, value) = if matches!(op_text.as_str(), "->" | "->>") {
            (self.lower_expr(rhs, src)?, self.lower_expr(lhs, src)?)
        } else {
            (self.lower_expr(lhs, src)?, self.lower_expr(rhs, src)?)
        };
        // Super-assignment (`<<-` or `->>`) must be recorded so the checker
        // (and AST consumers) can distinguish it from plain assignment.
        // The statement form `x <<- v` lowers to `Stmt::Assign` carrying
        // the marker on the inner `Expr::BinOp` (mirroring how the rest of
        // the AST represents assignment-as-expression).
        let value = if matches!(op_text.as_str(), "<<-" | "->>") {
            // Re-wrap the RHS so the SuperAssign marker survives in a form
            // downstream code already understands.
            let span = self.span(n);
            Expr::BinOp {
                op: BinOpKind::SuperAssign,
                lhs: Box::new(target.clone()),
                rhs: Box::new(value),
                span,
            }
        } else {
            value
        };
        Some(Stmt::Assign {
            target,
            value,
            span: self.span(n),
        })
    }

    fn lower_if(&self, n: Node, src: &str) -> Option<Stmt> {
        let cond = self.lower_expr(n.child_by_field_name("condition")?, src)?;
        let consequence = n.child_by_field_name("consequence")?;
        let then = self.lower_block(consequence, src);
        let else_ = n
            .child_by_field_name("alternative")
            .map(|alt| self.lower_block(alt, src));
        Some(Stmt::If {
            cond,
            then,
            else_,
            span: self.span(n),
        })
    }

    /// Lower an `if_statement` in expression position (e.g. the RHS of
    /// `x <- if (cond) 1L else 2L`). Unlike `lower_if` which produces a
    /// `Stmt::If`, this produces an `Expr::If` whose branches are
    /// lowered as expressions (the last expression in a braced body
    /// becomes the branch's value).
    ///
    /// Side effects in intermediate statements within a braced branch
    /// (e.g. `if (cond) { y <- 1; y + 1 }`) are NOT walked for
    /// diagnostics in this path. Users who need full diagnostics should
    /// use the statement form. The type inference is correct regardless
    /// (the branch type is the last expression's type).
    fn lower_if_expr(&self, n: Node, src: &str) -> Option<Expr> {
        let cond = self.lower_expr(n.child_by_field_name("condition")?, src)?;
        let consequence = n.child_by_field_name("consequence")?;
        let then = self.lower_expr(consequence, src)?;
        let else_ = n
            .child_by_field_name("alternative")
            .and_then(|alt| self.lower_expr(alt, src))
            .map(Box::new);
        Some(Expr::If {
            cond: Box::new(cond),
            then: Box::new(then),
            else_,
            span: self.span(n),
        })
    }

    fn lower_for(&self, n: Node, src: &str) -> Option<Stmt> {
        let variable = n.child_by_field_name("variable")?;
        let name = text(variable, src)?;
        let iter = self.lower_expr(n.child_by_field_name("sequence")?, src)?;
        let body = self.lower_block(n.child_by_field_name("body")?, src);
        Some(Stmt::For {
            name,
            name_span: self.span(variable),
            iter,
            body,
            span: self.span(n),
        })
    }

    fn lower_while(&self, n: Node, src: &str) -> Stmt {
        let body = self.lower_block(n.child_by_field_name("body").unwrap_or(n), src);
        let cond = self
            .lower_expr(n.child_by_field_name("condition").unwrap_or(n), src)
            .unwrap_or(Expr::Unknown(self.span(n)));
        Stmt::While {
            cond,
            body,
            span: self.span(n),
        }
    }

    fn lower_repeat(&self, n: Node, src: &str) -> Stmt {
        let body = self.lower_block(n.child_by_field_name("body").unwrap_or(n), src);
        Stmt::While {
            cond: Expr::Logical(true, self.span(n)),
            body,
            span: self.span(n),
        }
    }

    /// Preserve a brace used in statement position as one block expression.
    ///
    /// A block carries every represented child; malformed children remain
    /// owned by `SourceFile::parse_errors`.
    fn lower_braced_as_stmt(&self, n: Node, src: &str) -> Stmt {
        Stmt::Expr(Expr::Block {
            body: self.lower_block(n, src),
            span: self.span(n),
        })
    }

    fn lower_block(&self, n: Node, src: &str) -> Vec<Stmt> {
        let mut out = Vec::new();
        if n.kind() == "braced_expression" {
            let mut cur = n.walk();
            for ch in n.named_children(&mut cur) {
                if let Some(s) = self.lower_stmt(ch, src) {
                    out.push(s);
                }
            }
        } else if let Some(s) = self.lower_stmt(n, src) {
            out.push(s);
        }
        out
    }

    fn lower_function_def_as_stmt(&self, n: Node, src: &str) -> Option<Stmt> {
        let params = self.lower_params(n.child_by_field_name("parameters")?, src);
        let body = self.lower_block(n.child_by_field_name("body")?, src);
        Some(Stmt::FunctionDef {
            params,
            body,
            span: self.span(n),
        })
    }

    fn lower_params(&self, n: Node, src: &str) -> Vec<Param> {
        let mut out = Vec::new();
        let mut cur = n.walk();
        for ch in n.named_children(&mut cur) {
            if ch.kind() == "parameter" {
                let name = text(ch.child_by_field_name("name").unwrap_or(ch), src)
                    .unwrap_or_else(|| "?".into());
                let default = ch
                    .child_by_field_name("default")
                    .and_then(|n| self.lower_expr(n, src));
                out.push(Param {
                    name,
                    default,
                    span: self.span(ch),
                });
            }
        }
        out
    }

    fn lower_expr(&self, n: Node, src: &str) -> Option<Expr> {
        crate::stack::grow(|| self.lower_expr_inner(n, src))
    }

    fn lower_expr_inner(&self, n: Node, src: &str) -> Option<Expr> {
        match n.kind() {
            // Comments have their own SourceFile metadata for suppressions and
            // tooling. They are not expressions in the executable AST.
            "comment" => None,
            "true" => Some(Expr::Logical(true, self.span(n))),
            "false" => Some(Expr::Logical(false, self.span(n))),
            "null" => Some(Expr::Null(self.span(n))),
            "identifier" | "dots" | "dot_dot_i" => Some(Expr::Ident {
                name: text(n, src)?,
                span: self.span(n),
            }),
            "integer" => {
                let raw = text(n, src)?;
                let stripped = raw.trim_end_matches('L').trim_end_matches('l');
                let span = self.span(n);
                // L requests R's 32-bit integer storage. Fractional and
                // out-of-range values remain doubles, even with this suffix.
                let value = if let Some(hex) = stripped
                    .strip_prefix("0x")
                    .or_else(|| stripped.strip_prefix("0X"))
                {
                    u64::from_str_radix(hex, 16).ok().map(|value| value as f64)
                } else {
                    stripped.parse::<f64>().ok()
                };
                match value {
                    Some(value)
                        if (0.0..=i32::MAX as f64).contains(&value) && value.fract() == 0.0 =>
                    {
                        Some(Expr::Integer(value as i64, span))
                    }
                    Some(value) => Some(Expr::Double(value, span)),
                    // Unsupported numeric spellings must preserve the enclosing
                    // statement rather than disappear through ? propagation.
                    None => Some(Expr::Unknown(span)),
                }
            }
            "float" | "nan" | "inf" => {
                let raw = text(n, src)?;
                let span = self.span(n);
                let parsed = match raw.as_str() {
                    "Inf" | "inf" => f64::INFINITY,
                    "-Inf" | "-inf" => f64::NEG_INFINITY,
                    "NaN" | "nan" => f64::NAN,
                    s => match s.parse::<f64>() {
                        Ok(v) => v,
                        // Unparseable float token: yield Unknown rather
                        // than `None`, which would drop the enclosing
                        // statement via `?`-propagation.
                        Err(_) => return Some(Expr::Unknown(span)),
                    },
                };
                Some(Expr::Double(parsed, span))
            }
            "complex" => Some(Expr::Unknown(self.span(n))),
            "string" => {
                let raw = text(n, src)?;
                Some(Expr::String(unquote_r_string(&raw), self.span(n)))
            }
            "na" => {
                let raw = text(n, src)?;
                let t = match raw.as_str() {
                    "NA" => crate::types::RType::scalar(crate::types::Mode::Logical),
                    "NA_integer_" => crate::types::RType::scalar(crate::types::Mode::Integer),
                    "NA_real_" => crate::types::RType::scalar(crate::types::Mode::Double),
                    "NA_complex_" => crate::types::RType::scalar(crate::types::Mode::Complex),
                    "NA_character_" => crate::types::RType::scalar(crate::types::Mode::Character),
                    _ => crate::types::RType::unknown(),
                };
                Some(Expr::Na(t, self.span(n)))
            }
            "call" => self.lower_call(n, src),
            "binary_operator" => self.lower_binary(n, src),
            "extract_operator" => self.lower_extract(n, src),
            "namespace_operator" => self.lower_namespace(n, src),
            "unary_operator" => self.lower_unary(n, src),
            "subset" => self.lower_index(n, src, IndexKind::Single),
            "subset2" => self.lower_index(n, src, IndexKind::Double),
            "function_definition" => self.lower_function_literal(n, src),
            "parenthesized_expression" => {
                let mut cur = n.walk();
                if let Some(ch) = n
                    .named_children(&mut cur)
                    .find(|child| child.kind() != "comment")
                {
                    return self.lower_expr(ch, src);
                }
                None
            }
            "braced_expression" => {
                let body = self.lower_block(n, src);
                let span = self.span(n);
                if text(n, src).is_some_and(|source| {
                    let source = source.trim();
                    source.starts_with("{{") && source.ends_with("}}")
                }) {
                    return Some(Expr::Block {
                        body: vec![Stmt::Expr(Expr::Block { body, span })],
                        span,
                    });
                }
                Some(Expr::Block { body, span })
            }
            "if_statement" => self.lower_if_expr(n, src),
            _ => {
                tracing::trace!(kind = n.kind(), "unhandled expr");
                Some(Expr::Unknown(self.span(n)))
            }
        }
    }

    fn lower_call(&self, n: Node, src: &str) -> Option<Expr> {
        let func = self.lower_expr(n.child_by_field_name("function")?, src)?;
        let args = self.lower_arguments(n.child_by_field_name("arguments"), src);
        Some(Expr::Call {
            func: Box::new(func),
            args,
            span: self.span(n),
        })
    }

    fn lower_index(&self, n: Node, src: &str, kind: IndexKind) -> Option<Expr> {
        // subset/subset2 share the same shape as call: `function` + `arguments`.
        let base = self.lower_expr(n.child_by_field_name("function")?, src)?;
        let span = self.span(n);
        let args = self.lower_arguments(n.child_by_field_name("arguments"), src);
        Some(Expr::Index {
            base: Box::new(base),
            kind,
            args,
            span,
        })
    }

    fn lower_arguments(&self, maybe: Option<Node>, src: &str) -> Vec<Arg> {
        let Some(args_node) = maybe else {
            return Vec::new();
        };
        let missing = |node: Node| {
            let mut span = self.span(node);
            span.end = span.start;
            Arg {
                name: None,
                value: Expr::Missing(span),
                span,
            }
        };
        let mut out = Vec::new();
        let mut pending = None;
        let mut saw_comma = false;
        let mut cursor = args_node.walk();
        // Commas are named children too. Walking argument nodes alone drops
        // omitted slots and shifts every later positional binding.
        for child in args_node.named_children(&mut cursor) {
            match child.kind() {
                "argument" => pending = Some(self.lower_arg(child, src)),
                "comma" => {
                    out.push(pending.take().unwrap_or_else(|| missing(child)));
                    saw_comma = true;
                }
                "comment" => {}
                _ => {
                    let span = self.span(child);
                    pending = Some(Arg {
                        name: None,
                        value: Expr::Unknown(span),
                        span,
                    });
                }
            }
        }
        if let Some(argument) = pending {
            out.push(argument);
        } else if saw_comma {
            out.push(missing(
                args_node.child_by_field_name("close").unwrap_or(args_node),
            ));
        }
        out
    }

    fn lower_arg(&self, n: Node, src: &str) -> Arg {
        let span = self.span(n);
        let name = n
            .child_by_field_name("name")
            .and_then(|node| text(node, src).map(decode_name_token));
        let value = match n.child_by_field_name("value") {
            Some(node) => self.lower_expr(node, src).unwrap_or(Expr::Unknown(span)),
            None => Expr::Missing(span),
        };
        Arg { name, value, span }
    }

    fn lower_binary(&self, n: Node, src: &str) -> Option<Expr> {
        // Peel the left spine iteratively: a left-associative chain
        // (`1 + 1 + ... + 1`, `x |> f() |> g()`) is as deep as it is long
        // in the CST, and lowering must not recurse once per operator
        // (#842). The right-hand operands still lower recursively, so
        // real nesting keeps the syntax depth limit.
        // Fast path: most binary nodes are not part of a chain, and the
        // iterative fold below needs a heap-allocated spine.
        let root_op = n.child_by_field_name("operator")?;
        let root_op_text = root_op.utf8_text(src.as_bytes()).ok()?;
        let root_lhs = n.child_by_field_name("lhs")?;
        if root_lhs.kind() != "binary_operator" {
            let lhs = self.lower_expr(root_lhs, src)?;
            let rhs = self.lower_expr(n.child_by_field_name("rhs")?, src)?;
            return binary_expression(root_op_text, lhs, rhs, self.span(n), self.span(root_op));
        }
        let mut spine = Vec::new();
        let mut current = n;
        loop {
            let op_node = current.child_by_field_name("operator")?;
            let op_text = op_node.utf8_text(src.as_bytes()).ok()?;
            spine.push((current, op_text, self.span(op_node)));
            match current.child_by_field_name("lhs") {
                // The grammar nests a left-associative chain through the
                // `lhs` field only; a `binary_operator` on the right is
                // syntax-bounded and safely lowered recursively.
                Some(lhs) if lhs.kind() == "binary_operator" => current = lhs,
                _ => break,
            }
        }
        // Folding the peeled spine from the innermost node outwards
        // preserves the CST's association because only `lhs` edges join the
        // spine. A right-associative operator such as `^` nests through its
        // right operand, so it never forms a left spine and is lowered by
        // the recursive call above instead of folded here.
        let mut expr = self.lower_expr(current.child_by_field_name("lhs")?, src)?;
        for (node, op, op_span) in spine.into_iter().rev() {
            let rhs = self.lower_expr(node.child_by_field_name("rhs")?, src)?;
            expr = binary_expression(op, expr, rhs, self.span(node), op_span)?;
        }
        Some(expr)
    }

    fn lower_unary(&self, n: Node, src: &str) -> Option<Expr> {
        let op_node = n.child_by_field_name("operator")?;
        let op_text = text(op_node, src)?;
        // unary_operator in this grammar has fields `operator` + `operand`
        // OR `rhs` depending on version; try both.
        let expr_node = n
            .child_by_field_name("operand")
            .or_else(|| n.child_by_field_name("rhs"))?;
        let expr = self.lower_expr(expr_node, src)?;
        let span = self.span(n);
        let op = match op_text.as_str() {
            "-" => UnaryOpKind::Neg,
            // `+` over a numeric literal is that literal: same value and
            // type, and a classless literal never dispatches `Ops`. Folding
            // it keeps every literal proof `2` has (`x[+2]`, `switch(+2L)`).
            "+" if matches!(expr, Expr::Integer(..) | Expr::Double(..)) => return Some(expr),
            "+" => UnaryOpKind::Pos,
            "!" => UnaryOpKind::Not,
            // Preserve a one-sided formula's RHS for consumers such as
            // purrr callbacks. Like binary `~`, it is a quoting call.
            "~" => {
                return Some(Expr::Call {
                    func: Box::new(Expr::Ident {
                        name: "~".into(),
                        span: self.span(op_node),
                    }),
                    args: vec![Arg {
                        name: None,
                        span: self.span(expr_node),
                        value: expr,
                    }],
                    span,
                });
            }
            _ => return Some(Expr::Unknown(span)),
        };
        Some(Expr::UnaryOp {
            op,
            expr: Box::new(expr),
            span,
        })
    }

    fn lower_extract(&self, n: Node, src: &str) -> Option<Expr> {
        // Both `$` and `@` are extract_operator nodes, but their runtime
        // semantics differ. Preserve the operator for inference and walks.
        let base = self.lower_expr(n.child_by_field_name("lhs")?, src)?;
        let rhs = n.child_by_field_name("rhs")?;
        let rhs_span = self.span(rhs);
        let name = text(rhs, src).map(decode_name_token).unwrap_or_default();
        let span = self.span(n);
        Some(Expr::Index {
            base: Box::new(base),
            kind: match text(n.child_by_field_name("operator")?, src)?.as_str() {
                "@" => IndexKind::Slot,
                _ => IndexKind::Dollar,
            },
            args: vec![Arg {
                name: Some(name.clone()),
                value: Expr::Ident {
                    name,
                    span: rhs_span,
                },
                span: rhs_span,
            }],
            span,
        })
    }

    /// Lower a namespace-qualified name: `pkg::fn` or `pkg:::fn`.
    ///
    /// We preserve the full qualified name (`pkg::fn`) in the
    /// `Expr::Ident`. The checker then has two ways to handle it:
    ///
    ///   * In call position (`pkg::fn(args)`), `infer_call` strips the
    ///     `pkg::` prefix for typeshed / FnTable lookups, so
    ///     `stats::rnorm(10)` resolves the same way `rnorm(10)` does.
    ///   * In value position (`x <- pkg::fn`), the checker treats any
    ///     `::`-containing name as an opaque cross-package reference
    ///     and does NOT emit RY010, since we don't model other
    ///     packages' export tables.
    ///
    /// Both `::` (exported) and `:::` (internal/unexported) are
    /// preserved. Quoted namespace components carry their semantic R names;
    /// the span retains their original source spelling.
    fn lower_namespace(&self, n: Node, src: &str) -> Option<Expr> {
        let span = self.span(n);
        let lhs = match n.child_by_field_name("lhs") {
            Some(lhs) => lhs,
            None => {
                tracing::trace!("namespace_operator without lhs");
                return Some(Expr::Unknown(span));
            }
        };
        let pkg = match text(lhs, src) {
            Some(t) => t,
            None => return Some(Expr::Unknown(span)),
        };
        let pkg = decode_name_token(pkg);
        let rhs = match n.child_by_field_name("rhs") {
            Some(rhs) => rhs,
            None => {
                tracing::trace!("namespace_operator without rhs");
                return Some(Expr::Unknown(span));
            }
        };
        let raw = match text(rhs, src) {
            Some(t) => t,
            None => return Some(Expr::Unknown(span)),
        };
        // Decode each syntactically quoted component exactly once. In
        // particular, a string whose *value* resembles raw-string syntax is
        // still that literal value, not a second string to unquote.
        let name = decode_name_token(raw);
        // Detect the operator (`::` vs `:::`) by scanning the node's
        // anonymous children. We preserve it so the checker can tell
        // exported (`::`) from internal (`:::`) references if needed,
        // while the span retains the original source spelling.
        let op = namespace_op(n, src).unwrap_or("::");
        let full_name = format!("{}{}{}", pkg, op, name);
        Some(Expr::Ident {
            name: full_name,
            span,
        })
    }

    fn lower_function_literal(&self, n: Node, src: &str) -> Option<Expr> {
        let params = self.lower_params(n.child_by_field_name("parameters")?, src);
        let body = self.lower_block(n.child_by_field_name("body")?, src);
        Some(Expr::Function {
            params,
            body,
            span: self.span(n),
        })
    }
}

/// Build the AST node for one binary operator from already-lowered
/// operands. Split out of `lower_binary` so a left-associative chain can
/// fold its peeled spine iteratively (#842).
fn binary_expression(
    op_text: &str,
    lhs: Expr,
    rhs: Expr,
    span: Span,
    op_span: Span,
) -> Option<Expr> {
    let op = match op_text {
        "+" => BinOpKind::Add,
        "-" => BinOpKind::Sub,
        // `**` is R's alternate spelling of `^` (power), not multiply.
        "*" => BinOpKind::Mul,
        "**" => BinOpKind::Pow,
        "/" => BinOpKind::Div,
        "^" => BinOpKind::Pow,
        "%%" => BinOpKind::Mod,
        "%/%" => BinOpKind::IDiv,
        ":" => BinOpKind::Colon,
        "<" => BinOpKind::Lt,
        "<=" => BinOpKind::Le,
        ">" => BinOpKind::Gt,
        ">=" => BinOpKind::Ge,
        "==" => BinOpKind::Eq,
        "!=" => BinOpKind::Ne,
        "&" => BinOpKind::And,
        "&&" => BinOpKind::AndAnd,
        "|" => BinOpKind::Or,
        "||" => BinOpKind::OrOr,
        "%in%" => BinOpKind::In,
        "|>" => BinOpKind::PipeNative,
        "%>%" => BinOpKind::PipeForward,
        "%T>%" => BinOpKind::PipeTee,
        "%<>%" => BinOpKind::PipeAssign,
        // Assignment operators in expression position (e.g. the
        // inner assignment in `a <- b <- 1L`). These return the
        // assigned value in R, so `infer_binop` returns the RHS
        // type for them. Rightward assignments need swapped operands.
        "<-" | "=" => BinOpKind::Assign,
        "<<-" => BinOpKind::SuperAssign,
        "->" | "->>" => {
            // Right-assigned: `a -> b` is `b <- a`. Swap operands.
            return Some(Expr::BinOp {
                op: if op_text == "->>" {
                    BinOpKind::SuperAssign
                } else {
                    BinOpKind::Assign
                },
                lhs: Box::new(rhs),
                rhs: Box::new(lhs),
                span,
            });
        }
        _ => {
            tracing::trace!(op = op_text, "user-defined infix op");
            return Some(Expr::Call {
                func: Box::new(Expr::Ident {
                    name: op_text.to_string(),
                    span: op_span,
                }),
                args: vec![
                    Arg {
                        name: None,
                        span,
                        value: lhs,
                    },
                    Arg {
                        name: None,
                        span,
                        value: rhs,
                    },
                ],
                span,
            });
        }
    };
    Some(Expr::BinOp {
        op,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
        span,
    })
}

fn decode_name_token(raw: String) -> String {
    let is_raw_string = raw
        .strip_prefix(['r', 'R'])
        .is_some_and(|rest| rest.starts_with(['"', '\'']));
    if is_raw_string || (raw.len() >= 2 && (raw.starts_with('"') || raw.starts_with('\''))) {
        unquote_r_string(&raw)
    } else if raw.starts_with('`') && raw.ends_with('`') && raw.len() >= 2 {
        decode_r_quoted_name(&raw).unwrap_or(raw)
    } else {
        raw
    }
}
