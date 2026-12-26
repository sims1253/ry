//! Lowering the tree-sitter CST into the ry AST.

use super::*;

impl RParser {
    pub(super) fn lower_stmt<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        // Lowering recurses once per `else if` arm and per nesting level.
        crate::stack::grow_depth(depth, || self.lower_stmt_inner(n, src, ids, cursors, depth))
    }

    fn lower_stmt_inner<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        match ids.kind(n) {
            NodeKind::BinaryOperator => {
                if let Some(b) = self.try_lower_assign(n, src, ids, cursors, depth) {
                    return Some(b);
                }
                Some(Stmt::Expr(self.lower_binary(n, src, ids, cursors, depth)?))
            }
            NodeKind::Call => Some(Stmt::Expr(self.lower_call(n, src, ids, cursors, depth)?)),
            // These control-flow keywords have no dedicated compact-AST
            // statement variants. Preserve them as identifiers so checker
            // flow analyses can recognize their terminating effect.
            NodeKind::BreakKw => Some(Stmt::Expr(Expr::Ident {
                name: "break".to_string(),
                span: self.span(n),
            })),
            NodeKind::NextKw => Some(Stmt::Expr(Expr::Ident {
                name: "next".to_string(),
                span: self.span(n),
            })),
            NodeKind::Identifier => Some(Stmt::Expr(Expr::Ident {
                name: text(n, src)?,
                span: self.span(n),
            })),
            NodeKind::IfStatement => self.lower_if(n, src, ids, cursors, depth),
            NodeKind::ForStatement => self.lower_for(n, src, ids, cursors, depth),
            NodeKind::WhileStatement => self.lower_while(n, src, ids, cursors, depth),
            NodeKind::RepeatStatement => self.lower_repeat(n, src, ids, cursors, depth),
            NodeKind::BracedExpression => {
                Some(self.lower_braced_as_stmt(n, src, ids, cursors, depth))
            }
            NodeKind::FunctionDefinition => {
                self.lower_function_def_as_stmt(n, src, ids, cursors, depth)
            }
            _ => {
                // Fallback: any expression node (string, integer, float,
                // na, null, true, false, subset, etc.) appearing in
                // statement position is wrapped as a bare expression
                // statement. Without this, function-body trailing
                // expressions like `function() "hello"` would be silently
                // dropped, breaking return-type inference.
                if let Some(e) = self.lower_expr(n, src, ids, cursors, depth + 1) {
                    Some(Stmt::Expr(e))
                } else {
                    tracing::trace!(kind = n.kind(), "unhandled top-level stmt");
                    None
                }
            }
        }
    }

    fn try_lower_assign<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        let op_node = n.child_by_field_id(ids.f_operator)?;
        let op_text = text_slice(op_node, src)?;
        // tree-sitter-r emits the super-assignment operator as the token
        // `<<-`, not `<<`. Matching `<<` silently fails for every
        // super-assignment and lets it fall through to `lower_binary`,
        // which mis-lowers it.
        if !matches!(op_text, "<-" | "<<-" | "=" | "->" | "->>" | ":=") {
            return None;
        }
        let lhs = n.child_by_field_id(ids.f_lhs)?;
        let rhs = n.child_by_field_id(ids.f_rhs)?;
        if op_text == ":=" && ids.kind(lhs) != NodeKind::Identifier {
            return None;
        }
        let next_depth = depth + 1;
        let (target, value) = if matches!(op_text, "->" | "->>") {
            (
                self.lower_expr(rhs, src, ids, cursors, next_depth)?,
                self.lower_expr(lhs, src, ids, cursors, next_depth)?,
            )
        } else {
            (
                self.lower_expr(lhs, src, ids, cursors, next_depth)?,
                self.lower_expr(rhs, src, ids, cursors, next_depth)?,
            )
        };
        // Super-assignment (`<<-` or `->>`) must be recorded so the checker
        // (and AST consumers) can distinguish it from plain assignment.
        // The statement form `x <<- v` lowers to `Stmt::Assign` carrying
        // the marker on the inner `Expr::BinOp` (mirroring how the rest of
        // the AST represents assignment-as-expression).
        let value = if matches!(op_text, "<<-" | "->>") {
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

    fn lower_if<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        let next_depth = depth + 1;
        let cond = self.lower_expr(
            n.child_by_field_id(ids.f_condition)?,
            src,
            ids,
            cursors,
            next_depth,
        )?;
        let consequence = n.child_by_field_id(ids.f_consequence)?;
        let then = self.lower_block(consequence, src, ids, cursors, next_depth);
        let else_ = n
            .child_by_field_id(ids.f_alternative)
            .map(|alt| self.lower_block(alt, src, ids, cursors, next_depth));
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
    fn lower_if_expr<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        let next_depth = depth + 1;
        let cond = self.lower_expr(
            n.child_by_field_id(ids.f_condition)?,
            src,
            ids,
            cursors,
            next_depth,
        )?;
        let consequence = n.child_by_field_id(ids.f_consequence)?;
        let then = self.lower_expr(consequence, src, ids, cursors, next_depth)?;
        let else_ = n
            .child_by_field_id(ids.f_alternative)
            .and_then(|alt| self.lower_expr(alt, src, ids, cursors, next_depth))
            .map(Box::new);
        Some(Expr::If {
            cond: Box::new(cond),
            then: Box::new(then),
            else_,
            span: self.span(n),
        })
    }

    fn lower_for<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        let next_depth = depth + 1;
        let variable = n.child_by_field_id(ids.f_variable)?;
        let name = text(variable, src)?;
        let iter = self.lower_expr(
            n.child_by_field_id(ids.f_sequence)?,
            src,
            ids,
            cursors,
            next_depth,
        )?;
        let body = self.lower_block(
            n.child_by_field_id(ids.f_body)?,
            src,
            ids,
            cursors,
            next_depth,
        );
        Some(Stmt::For {
            name,
            name_span: self.span(variable),
            iter,
            body,
            span: self.span(n),
        })
    }

    fn lower_while<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        let next_depth = depth + 1;
        let cond = self
            .lower_expr(
                n.child_by_field_id(ids.f_condition)?,
                src,
                ids,
                cursors,
                next_depth,
            )
            .unwrap_or(Expr::Unknown(self.span(n)));
        let body = self.lower_block(
            n.child_by_field_id(ids.f_body)?,
            src,
            ids,
            cursors,
            next_depth,
        );
        Some(Stmt::While {
            cond,
            body,
            span: self.span(n),
        })
    }

    fn lower_repeat<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        let body = self.lower_block(
            n.child_by_field_id(ids.f_body)?,
            src,
            ids,
            cursors,
            depth + 1,
        );
        Some(Stmt::While {
            cond: Expr::Logical(true, self.span(n)),
            body,
            span: self.span(n),
        })
    }

    /// Preserve a brace used in statement position as one block expression.
    ///
    /// A block carries every represented child; malformed children remain
    /// owned by `SourceFile::parse_errors`.
    fn lower_braced_as_stmt<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Stmt {
        Stmt::Expr(Expr::Block {
            body: self.lower_block(n, src, ids, cursors, depth + 1),
            span: self.span(n),
        })
    }

    fn lower_block<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Vec<Stmt> {
        let mut out = Vec::new();
        if ids.kind(n) == NodeKind::BracedExpression {
            let mut cursor = cursors.take(n);
            if cursor.goto_first_child() {
                loop {
                    let ch = cursor.node();
                    if ch.is_named()
                        && let Some(s) = self.lower_stmt(ch, src, ids, cursors, depth)
                    {
                        out.push(s);
                    }
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
            cursors.put(cursor);
        } else if let Some(s) = self.lower_stmt(n, src, ids, cursors, depth) {
            out.push(s);
        }
        out
    }

    fn lower_function_def_as_stmt<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Stmt> {
        let next_depth = depth + 1;
        let params = self.lower_params(
            n.child_by_field_id(ids.f_parameters)?,
            src,
            ids,
            cursors,
            next_depth,
        );
        let body = self.lower_block(
            n.child_by_field_id(ids.f_body)?,
            src,
            ids,
            cursors,
            next_depth,
        );
        Some(Stmt::FunctionDef {
            params,
            body,
            span: self.span(n),
        })
    }

    fn lower_params<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Vec<Param> {
        let mut out = Vec::new();
        let mut cursor = cursors.take(n);
        if cursor.goto_first_child() {
            loop {
                let ch = cursor.node();
                if ch.is_named() && ids.kind(ch) == NodeKind::Parameter {
                    let name = text(ch.child_by_field_id(ids.f_name).unwrap_or(ch), src)
                        .unwrap_or_else(|| "?".into());
                    let default = ch
                        .child_by_field_id(ids.f_default)
                        .and_then(|node| self.lower_expr(node, src, ids, cursors, depth));
                    out.push(Param {
                        name,
                        default,
                        span: self.span(ch),
                    });
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        cursors.put(cursor);
        out
    }

    fn lower_expr<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        let kind = ids.kind(n);
        // Fast leaf dispatch without touching `stack::grow`.
        match kind {
            NodeKind::Identifier | NodeKind::Dots | NodeKind::DotDotI => Some(Expr::Ident {
                name: text(n, src)?,
                span: self.span(n),
            }),
            // Comments have their own SourceFile metadata for suppressions and
            // tooling. They are not expressions in the executable AST.
            NodeKind::Comment => None,
            NodeKind::TrueKw => Some(Expr::Logical(true, self.span(n))),
            NodeKind::FalseKw => Some(Expr::Logical(false, self.span(n))),
            NodeKind::NullKw => Some(Expr::Null(self.span(n))),
            NodeKind::Integer => {
                let raw = text_slice(n, src)?;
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
            NodeKind::Float | NodeKind::Nan | NodeKind::Inf => {
                let raw = text_slice(n, src)?;
                let span = self.span(n);
                let parsed = match raw {
                    "Inf" | "inf" => f64::INFINITY,
                    "-Inf" | "-inf" => f64::NEG_INFINITY,
                    "NaN" | "nan" => f64::NAN,
                    s if s.starts_with("0x") || s.starts_with("0X") => match parse_r_hex_float(s) {
                        Some(v) => v,
                        None => return Some(Expr::Unknown(span)),
                    },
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
            NodeKind::StringLit => {
                let raw = text_slice(n, src)?;
                Some(Expr::String(unquote_r_string(raw), self.span(n)))
            }
            NodeKind::Na => {
                let raw = text_slice(n, src)?;
                let t = match raw {
                    "NA" => crate::types::RType::scalar(crate::types::Mode::Logical),
                    "NA_integer_" => crate::types::RType::scalar(crate::types::Mode::Integer),
                    "NA_real_" => crate::types::RType::scalar(crate::types::Mode::Double),
                    "NA_complex_" => crate::types::RType::scalar(crate::types::Mode::Complex),
                    "NA_character_" => crate::types::RType::scalar(crate::types::Mode::Character),
                    _ => crate::types::RType::unknown(),
                };
                Some(Expr::Na(t, self.span(n)))
            }
            NodeKind::Complex => Some(Expr::Unknown(self.span(n))),
            _ => crate::stack::grow_depth(depth, || {
                self.lower_compound_expr(n, kind, src, ids, cursors, depth)
            }),
        }
    }

    fn lower_compound_expr<'t>(
        &self,
        n: Node<'t>,
        kind: NodeKind,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        match kind {
            NodeKind::Call => self.lower_call(n, src, ids, cursors, depth),
            NodeKind::BinaryOperator => self.lower_binary(n, src, ids, cursors, depth),
            NodeKind::ExtractOperator => self.lower_extract(n, src, ids, cursors, depth),
            NodeKind::NamespaceOperator => self.lower_namespace(n, src, ids, cursors),
            NodeKind::UnaryOperator => self.lower_unary(n, src, ids, cursors, depth),
            NodeKind::Subset => self.lower_index(n, src, ids, cursors, depth, IndexKind::Single),
            NodeKind::Subset2 => self.lower_index(n, src, ids, cursors, depth, IndexKind::Double),
            NodeKind::FunctionDefinition => {
                self.lower_function_literal(n, src, ids, cursors, depth)
            }
            NodeKind::ParenthesizedExpression => {
                let mut cursor = cursors.take(n);
                let mut found = None;
                if cursor.goto_first_child() {
                    loop {
                        let ch = cursor.node();
                        if ch.is_named() && ids.kind(ch) != NodeKind::Comment {
                            found = Some(ch);
                            break;
                        }
                        if !cursor.goto_next_sibling() {
                            break;
                        }
                    }
                }
                cursors.put(cursor);
                found.and_then(|ch| self.lower_expr(ch, src, ids, cursors, depth + 1))
            }
            NodeKind::BracedExpression => {
                let body = self.lower_block(n, src, ids, cursors, depth + 1);
                let span = self.span(n);
                if text_slice(n, src).is_some_and(|source| {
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
            NodeKind::IfStatement => self.lower_if_expr(n, src, ids, cursors, depth),
            _ => {
                tracing::trace!(kind = n.kind(), "unhandled expr");
                Some(Expr::Unknown(self.span(n)))
            }
        }
    }

    fn lower_call<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        let next_depth = depth + 1;
        let func = self.lower_expr(
            n.child_by_field_id(ids.f_function)?,
            src,
            ids,
            cursors,
            next_depth,
        )?;
        let args = self.lower_arguments(
            n.child_by_field_id(ids.f_arguments),
            src,
            ids,
            cursors,
            next_depth,
        );
        Some(Expr::Call {
            func: Box::new(func),
            args,
            span: self.span(n),
        })
    }

    fn lower_index<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
        kind: IndexKind,
    ) -> Option<Expr> {
        let next_depth = depth + 1;
        // subset/subset2 share the same shape as call: `function` + `arguments`.
        let base = self.lower_expr(
            n.child_by_field_id(ids.f_function)?,
            src,
            ids,
            cursors,
            next_depth,
        )?;
        let span = self.span(n);
        let args = self.lower_arguments(
            n.child_by_field_id(ids.f_arguments),
            src,
            ids,
            cursors,
            next_depth,
        );
        Some(Expr::Index {
            base: Box::new(base),
            kind,
            args,
            span,
        })
    }

    fn lower_arguments<'t>(
        &self,
        maybe: Option<Node<'t>>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Vec<Arg> {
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
        let mut cursor = cursors.take(args_node);
        // Commas are named children too. Walking argument nodes alone drops
        // omitted slots and shifts every later positional binding.
        if cursor.goto_first_child() {
            loop {
                let child = cursor.node();
                if child.is_named() {
                    match ids.kind(child) {
                        NodeKind::Argument => {
                            pending = Some(self.lower_arg(child, src, ids, cursors, depth));
                        }
                        NodeKind::Comma => {
                            out.push(pending.take().unwrap_or_else(|| missing(child)));
                            saw_comma = true;
                        }
                        NodeKind::Comment => {}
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
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        cursors.put(cursor);
        if let Some(argument) = pending {
            out.push(argument);
        } else if saw_comma {
            out.push(missing(
                args_node
                    .child_by_field_id(ids.f_close)
                    .unwrap_or(args_node),
            ));
        }
        out
    }

    fn lower_arg<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Arg {
        let span = self.span(n);
        let name = n
            .child_by_field_id(ids.f_name)
            .and_then(|node| text_slice(node, src).map(decode_name_token));
        let value = match n.child_by_field_id(ids.f_value) {
            Some(node) => self
                .lower_expr(node, src, ids, cursors, depth)
                .unwrap_or(Expr::Unknown(span)),
            None => Expr::Missing(span),
        };
        Arg { name, value, span }
    }

    fn lower_binary<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        let next_depth = depth + 1;
        // Peel the left spine iteratively: a left-associative chain
        // (`1 + 1 + ... + 1`, `x |> f() |> g()`) is as deep as it is long
        // in the CST, and lowering must not recurse once per operator
        // (#842). The right-hand operands still lower recursively, so
        // real nesting keeps the syntax depth limit.
        // Fast path: most binary nodes are not part of a chain, and the
        // iterative fold below needs a heap-allocated spine.
        let root_op = n.child_by_field_id(ids.f_operator)?;
        let root_op_text = text_slice(root_op, src)?;
        let root_lhs = n.child_by_field_id(ids.f_lhs)?;
        if ids.kind(root_lhs) != NodeKind::BinaryOperator {
            let lhs = self.lower_expr(root_lhs, src, ids, cursors, next_depth)?;
            let rhs = self.lower_expr(
                n.child_by_field_id(ids.f_rhs)?,
                src,
                ids,
                cursors,
                next_depth,
            )?;
            return binary_expression(root_op_text, lhs, rhs, self.span(n), self.span(root_op));
        }
        let mut spine = Vec::new();
        let mut current = n;
        loop {
            let op_node = current.child_by_field_id(ids.f_operator)?;
            let op_text = text_slice(op_node, src)?;
            spine.push((current, op_text, self.span(op_node)));
            match current.child_by_field_id(ids.f_lhs) {
                // The grammar nests a left-associative chain through the
                // `lhs` field only; a `binary_operator` on the right is
                // syntax-bounded and safely lowered recursively.
                Some(lhs) if ids.kind(lhs) == NodeKind::BinaryOperator => current = lhs,
                _ => break,
            }
        }
        // Folding the peeled spine from the innermost node outwards
        // preserves the CST's association because only `lhs` edges join the
        // spine. A right-associative operator such as `^` nests through its
        // right operand, so it never forms a left spine and is lowered by
        // the recursive call above instead of folded here.
        let mut expr = self.lower_expr(
            current.child_by_field_id(ids.f_lhs)?,
            src,
            ids,
            cursors,
            next_depth,
        )?;
        for (node, op, op_span) in spine.into_iter().rev() {
            let rhs = self.lower_expr(
                node.child_by_field_id(ids.f_rhs)?,
                src,
                ids,
                cursors,
                next_depth,
            )?;
            expr = binary_expression(op, expr, rhs, self.span(node), op_span)?;
        }
        Some(expr)
    }

    fn lower_unary<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        let op_node = n.child_by_field_id(ids.f_operator)?;
        let op_text = text_slice(op_node, src)?;
        // unary_operator in this grammar has fields `operator` + `operand`
        // OR `rhs` depending on version; try both.
        let expr_node = ids
            .f_operand
            .and_then(|id| n.child_by_field_id(id))
            .or_else(|| n.child_by_field_id(ids.f_rhs))?;
        let expr = self.lower_expr(expr_node, src, ids, cursors, depth + 1)?;
        let span = self.span(n);
        let op = match op_text {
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

    fn lower_extract<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        // Both `$` and `@` are extract_operator nodes, but their runtime
        // semantics differ. Preserve the operator for inference and walks.
        let base = self.lower_expr(
            n.child_by_field_id(ids.f_lhs)?,
            src,
            ids,
            cursors,
            depth + 1,
        )?;
        let rhs = n.child_by_field_id(ids.f_rhs)?;
        let rhs_span = self.span(rhs);
        let name = text_slice(rhs, src)
            .map(decode_name_token)
            .unwrap_or_default();
        let span = self.span(n);
        Some(Expr::Index {
            base: Box::new(base),
            kind: match text_slice(n.child_by_field_id(ids.f_operator)?, src)? {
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
    fn lower_namespace<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
    ) -> Option<Expr> {
        let span = self.span(n);
        let lhs = match n.child_by_field_id(ids.f_lhs) {
            Some(lhs) => lhs,
            None => {
                tracing::trace!("namespace_operator without lhs");
                return Some(Expr::Unknown(span));
            }
        };
        let pkg = match text_slice(lhs, src) {
            Some(t) => decode_name_token(t),
            None => return Some(Expr::Unknown(span)),
        };
        let rhs = match n.child_by_field_id(ids.f_rhs) {
            Some(rhs) => rhs,
            None => {
                tracing::trace!("namespace_operator without rhs");
                return Some(Expr::Unknown(span));
            }
        };
        let name = match text_slice(rhs, src) {
            // Decode each syntactically quoted component exactly once. In
            // particular, a string whose *value* resembles raw-string syntax is
            // still that literal value, not a second string to unquote.
            Some(t) => decode_name_token(t),
            None => return Some(Expr::Unknown(span)),
        };
        // Detect the operator (`::` vs `:::`) by scanning the node's
        // anonymous children. We preserve it so the checker can tell
        // exported (`::`) from internal (`:::`) references if needed,
        // while the span retains the original source spelling.
        let mut cursor = cursors.take(n);
        let op = namespace_op(n, src, &mut cursor).unwrap_or("::");
        cursors.put(cursor);
        let mut full_name = String::with_capacity(pkg.len() + op.len() + name.len());
        full_name.push_str(&pkg);
        full_name.push_str(op);
        full_name.push_str(&name);
        Some(Expr::Ident {
            name: full_name,
            span,
        })
    }

    fn lower_function_literal<'t>(
        &self,
        n: Node<'t>,
        src: &str,
        ids: &GrammarIds,
        cursors: &mut CursorPool<'t>,
        depth: usize,
    ) -> Option<Expr> {
        let next_depth = depth + 1;
        let params = self.lower_params(
            n.child_by_field_id(ids.f_parameters)?,
            src,
            ids,
            cursors,
            next_depth,
        );
        let body = self.lower_block(
            n.child_by_field_id(ids.f_body)?,
            src,
            ids,
            cursors,
            next_depth,
        );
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

fn parse_r_hex_float(s: &str) -> Option<f64> {
    let rest = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    let (mantissa, exp) = match rest.find(['p', 'P']) {
        Some(idx) => {
            let exp_str = &rest[idx + 1..];
            let (neg, digits) = if let Some(d) = exp_str.strip_prefix('-') {
                (true, d)
            } else if let Some(d) = exp_str.strip_prefix('+') {
                (false, d)
            } else {
                (false, exp_str)
            };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut exp_val: i64 = 0;
            for b in digits.bytes() {
                exp_val = exp_val
                    .saturating_mul(10)
                    .saturating_add(i64::from(b - b'0'));
            }
            let signed = if neg {
                exp_val.saturating_neg()
            } else {
                exp_val
            };
            (&rest[..idx], signed)
        }
        None => (rest, 0),
    };

    let (int_digits, frac_digits) = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (mantissa, ""),
    };
    if (int_digits.is_empty() && frac_digits.is_empty())
        || !int_digits.bytes().all(|b| b.is_ascii_hexdigit())
        || !frac_digits.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }

    let hex_val = |b: u8| -> u64 {
        match b {
            b'0'..=b'9' => u64::from(b - b'0'),
            b'a'..=b'f' => u64::from(b - b'a' + 10),
            b'A'..=b'F' => u64::from(b - b'A' + 10),
            _ => unreachable!(),
        }
    };

    let mut mant: u64 = 0;
    let mut kept_digits = 0usize;
    let mut bin_exp: i64 = exp;
    let mut sticky = false;

    for b in int_digits.bytes() {
        let d = hex_val(b);
        if kept_digits == 0 && d == 0 {
            continue;
        }
        if kept_digits < 15 {
            mant = (mant << 4) | d;
            kept_digits += 1;
        } else {
            bin_exp = bin_exp.saturating_add(4);
            if d != 0 {
                sticky = true;
            }
        }
    }
    for b in frac_digits.bytes() {
        let d = hex_val(b);
        if kept_digits == 0 && d == 0 {
            bin_exp = bin_exp.saturating_sub(4);
        } else if kept_digits < 15 {
            mant = (mant << 4) | d;
            kept_digits += 1;
            bin_exp = bin_exp.saturating_sub(4);
        } else if d != 0 {
            sticky = true;
        }
    }

    if kept_digits == 0 {
        return Some(0.0);
    }
    if sticky {
        // `kept_digits == 15` guarantees `mant >= 1 << 56`, so bit 0 is
        // strictly below the 53-bit significand and half-way bit for every
        // normal and subnormal rounding shift (`shift >= 4`).
        mant |= 1;
    }

    let sig_bits = 64 - i64::from(mant.leading_zeros());
    let unbiased_exp = bin_exp.saturating_add(sig_bits - 1);
    if unbiased_exp > 1023 {
        return Some(f64::INFINITY);
    }
    if unbiased_exp < -1075 {
        return Some(0.0);
    }

    // Single round-to-nearest-even directly at the final IEEE-754 precision
    // (53 bits for normals, 0..=52 bits for subnormals) to avoid double rounding.
    let is_subnormal = unbiased_exp < -1022;
    let target_bits = if is_subnormal {
        unbiased_exp + 1075
    } else {
        53
    };
    let shift = sig_bits - target_bits;
    let mut sig = if shift <= 0 {
        mant << (-shift)
    } else {
        let shift_u = shift as u32;
        let quot = mant >> shift_u;
        let half = 1u64 << (shift_u - 1);
        let rem = mant & ((1u64 << shift_u) - 1);
        let round_up = rem > half || (rem == half && (quot & 1) == 1);
        quot + u64::from(round_up)
    };

    if is_subnormal {
        // If subnormal rounding carries into bit 52 (`1 << 52`), the bit
        // pattern is already the smallest positive normal `2^-1022`.
        return Some(f64::from_bits(sig));
    }

    let mut biased_exp = (unbiased_exp + 1023) as u64;
    if sig == (1u64 << 53) {
        sig >>= 1;
        biased_exp += 1;
        if biased_exp >= 2047 {
            return Some(f64::INFINITY);
        }
    }
    Some(f64::from_bits(
        (biased_exp << 52) | (sig & ((1u64 << 52) - 1)),
    ))
}

fn decode_name_token(raw: &str) -> String {
    let is_raw_string = raw
        .strip_prefix(['r', 'R'])
        .is_some_and(|rest| rest.starts_with(['"', '\'']));
    if is_raw_string || (raw.len() >= 2 && (raw.starts_with('"') || raw.starts_with('\''))) {
        unquote_r_string(raw)
    } else if raw.starts_with('`') && raw.ends_with('`') && raw.len() >= 2 {
        decode_r_quoted_name(raw).unwrap_or_else(|| raw.to_string())
    } else {
        raw.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_while_and_repeat_return_none_when_body_field_is_missing() {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_r::LANGUAGE.into())
            .unwrap();
        let src = "x <- 1\n";
        let tree = parser.parse(src, None).unwrap();
        let root = tree.root_node();
        let ids = grammar_ids();
        assert!(root.child_by_field_id(ids.f_body).is_none());

        let r_parser = RParser::new().unwrap();
        let mut cursors = CursorPool::new();
        assert!(
            r_parser
                .lower_while(root, src, ids, &mut cursors, 0)
                .is_none()
        );
        assert!(
            r_parser
                .lower_repeat(root, src, ids, &mut cursors, 0)
                .is_none()
        );
    }

    #[test]
    fn parse_r_hex_float_handles_integers_fractions_exponents_and_extremes() {
        assert_eq!(parse_r_hex_float("0x0"), Some(0.0));
        assert_eq!(parse_r_hex_float("0x0.0p0"), Some(0.0));
        assert_eq!(parse_r_hex_float("0x10"), Some(16.0));
        assert_eq!(parse_r_hex_float("0xFF"), Some(255.0));
        assert_eq!(parse_r_hex_float("0x1p3"), Some(8.0));
        assert_eq!(parse_r_hex_float("0X1P-3"), Some(0.125));
        assert_eq!(parse_r_hex_float("0x1.fp+2"), Some(7.75));
        assert_eq!(parse_r_hex_float("0x1.8"), Some(1.5));
        assert_eq!(parse_r_hex_float("0x.1"), Some(0.0625));
        assert_eq!(parse_r_hex_float("0x1.fffffffffffffp+1023"), Some(f64::MAX));
        assert_eq!(
            parse_r_hex_float("0x1.fffffffffffff8p+1023"),
            Some(f64::INFINITY)
        );
        assert_eq!(parse_r_hex_float("0x1p-1074"), Some(f64::from_bits(1)));
        assert_eq!(parse_r_hex_float("0x1p-1075"), Some(0.0));
        assert_eq!(
            parse_r_hex_float("0x1.00000000000001p-1075"),
            Some(f64::from_bits(1))
        );
        assert_eq!(
            parse_r_hex_float("0x1.00000000000000000001p-1075"),
            Some(f64::from_bits(1))
        );
        assert_eq!(parse_r_hex_float("0x1.8p-1074"), Some(f64::from_bits(2)));
        assert_eq!(
            parse_r_hex_float("0x1.fffffffffffffp-1023"),
            Some(f64::from_bits(1u64 << 52))
        );
        assert_eq!(parse_r_hex_float("0x1p2000"), Some(f64::INFINITY));
        assert_eq!(parse_r_hex_float("0x1p-2000"), Some(0.0));
        assert_eq!(
            parse_r_hex_float("0x10000000000000000"),
            Some(2f64.powi(64))
        );

        for invalid in [
            "0x", "0x.", "0xp3", "0x.p3", "0x1p", "0x1p+", "0x1px", "0x1.2.3",
        ] {
            assert_eq!(parse_r_hex_float(invalid), None, "{invalid}");
        }
    }
}
