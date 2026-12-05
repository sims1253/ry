use super::*;

#[derive(Debug)]
pub(super) struct Occurrence {
    pub(super) record: ReferenceRecord,
    pub(super) owner: Span,
    pub(super) eligible: bool,
    pub(super) observed: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ReferenceCapture {
    pub(super) definitions: Vec<ReferenceDefinition>,
    pub(super) declarations: HashMap<Span, DefinitionId>,
    pub(super) installed: HashSet<DefinitionId>,
    pub(super) occurrences: HashMap<Span, Occurrence>,
    pub(super) eligible_scopes: HashSet<Span>,
    pub(super) eager_argument_candidates: HashMap<Span, Span>,
}

impl ReferenceCapture {
    pub(crate) fn new(file: &SourceFile) -> Self {
        let mut capture = Self::default();
        capture.inventory_scope(
            &file.source,
            whole_file_span(&file.source),
            &[],
            &file.stmts,
            !file.parse_errors.is_empty(),
            file.parse_errors
                .iter()
                .min_by_key(|span| (span.start, span.end))
                .map(|span| ReferenceBlocker {
                    kind: "whole_scope",
                    cause: "parse_error",
                    span: Some(*span),
                    scope_span: whole_file_span(&file.source),
                }),
        );
        capture
    }

    fn source_backed(source: &str, span: Span) -> bool {
        span.start < span.end && source.get(span.start..span.end).is_some()
    }

    // This pass only inventories declarations/occurrences and rejects unsafe
    // scopes. It never matches a reference spelling to a declaration.
    fn inventory_scope(
        &mut self,
        source: &str,
        owner: Span,
        params: &[Param],
        stmts: &[Stmt],
        inherited_unsupported: bool,
        inherited_blocker: Option<ReferenceBlocker>,
    ) {
        let mut unsafe_scope = inherited_unsupported;
        let mut scope_blocker = inherited_blocker;
        let declaration_blocker = |cause, span| ReferenceBlocker {
            kind: "whole_scope",
            cause,
            span: Some(span),
            scope_span: owner,
        };
        let mut spellings = HashMap::<String, String>::new();
        let mut writes = HashMap::<String, usize>::new();
        let mut formals = HashSet::new();
        let mut declarations = Vec::new();
        let mut references = Vec::new();
        let mut functions = Vec::new();
        let mut defaults = Vec::new();
        let mut eager_candidates = Vec::new();
        for param in params {
            if let Some(key) = ordinary_spelling(&param.name) {
                if !formals.insert(key.to_string()) {
                    unsafe_scope = true;
                    scope_blocker
                        .get_or_insert_with(|| declaration_blocker("duplicate_formal", param.span));
                }
                spellings.insert(key.to_string(), param.name.clone());
            } else {
                unsafe_scope = true;
                scope_blocker
                    .get_or_insert_with(|| declaration_blocker("unsupported_formal", param.span));
            }
            // Param.span includes its default. Its name is the raw source token.
            let span = Span {
                end: param.span.start + param.name.len(),
                ..param.span
            };
            if source.get(span.start..span.end) == Some(param.name.as_str()) {
                declarations.push((
                    param.name.clone(),
                    span,
                    ReferenceDefinitionKind::Formal,
                    true,
                ));
            } else {
                unsafe_scope = true;
                scope_blocker
                    .get_or_insert_with(|| declaration_blocker("unbacked_formal", param.span));
            }
            if let Some(default) = &param.default {
                defaults.push(Stmt::Expr(default.clone()));
            }
        }
        let mut supported_prefix = true;
        let mut prefix_blocker: Option<ReferenceBlocker> = None;
        for statement in stmts {
            if supported_prefix && let Some(candidate) = eager_argument_candidate(source, statement)
            {
                eager_candidates.push(candidate);
            }
            let mut unsupported_statement = false;
            let mut statement_declarations = Vec::new();
            let mut statement_references = Vec::new();
            let mut excluded_targets = HashSet::new();
            let _ = walk_stmts(
                std::slice::from_ref(statement),
                Walk {
                    dollar_args: false,
                    assign_operands: false,
                    ..Walk::ALL
                },
                |node, _| {
                    match node {
                        AstNode::Stmt(Stmt::Assign { target, value, .. }) => {
                            if let Expr::Ident { name, span } = target {
                                excluded_targets.insert(*span);
                                if let Some(key) = ordinary_spelling(name) {
                                    // Equivalent spellings and writes to formals
                                    // remain outside the ordinary-local contract.
                                    if formals.contains(key)
                                        || spellings.get(key).is_some_and(|raw| raw != name)
                                    {
                                        unsafe_scope = true;
                                        scope_blocker.get_or_insert_with(|| {
                                            declaration_blocker(
                                                if formals.contains(key) {
                                                    "formal_write"
                                                } else {
                                                    "mixed_spelling"
                                                },
                                                *span,
                                            )
                                        });
                                    }
                                    spellings.insert(key.to_string(), name.clone());
                                    let count = writes.entry(key.to_string()).or_default();
                                    *count += 1;
                                    if *count > 1 && matches!(value, Expr::Function { .. }) {
                                        unsupported_statement = true;
                                    }
                                } else {
                                    unsafe_scope = true;
                                    scope_blocker.get_or_insert_with(|| {
                                        declaration_blocker("unsupported_declaration", *span)
                                    });
                                }
                                statement_declarations.push((
                                    name.clone(),
                                    *span,
                                    ReferenceDefinitionKind::Assignment,
                                ));
                                // Only certify ordinary left assignment from
                                // source tokens; the AST drops some operators.
                                let rhs = span_of(value);
                                let operator = source.get(span.end..rhs.start).map(str::trim);
                                if !matches!(operator, Some("<-" | "=")) || !simple_value(value) {
                                    unsupported_statement = true;
                                }
                            } else {
                                unsupported_statement = true;
                            }
                        }
                        AstNode::Stmt(Stmt::FunctionDef { params, body, span })
                        | AstNode::Expr(Expr::Function { params, body, span }) => {
                            functions.push((params.clone(), body.clone(), *span));
                            return ControlFlow::<(), Descend>::Continue(Descend::Skip);
                        }
                        AstNode::Stmt(
                            Stmt::If { .. }
                            | Stmt::For { .. }
                            | Stmt::While { .. }
                            | Stmt::Return { .. },
                        ) => unsupported_statement = true,
                        AstNode::Expr(Expr::Ident { name, span }) => {
                            if ordinary_spelling(name).is_none() {
                                unsupported_statement = true;
                            }
                            if !excluded_targets.contains(span)
                                && Self::source_backed(source, *span)
                            {
                                statement_references.push((name.clone(), *span));
                            }
                        }
                        AstNode::Expr(
                            Expr::Call { .. }
                            | Expr::BinOp { .. }
                            | Expr::UnaryOp { .. }
                            | Expr::Index { .. }
                            | Expr::If { .. }
                            | Expr::Unknown(_)
                            | Expr::Missing(_),
                        ) => unsupported_statement = true,
                        _ => {}
                    }
                    ControlFlow::Continue(Descend::Into)
                },
            );
            // Reject the entire opaque statement, including earlier children.
            // This boundary makes no argument/subexpression ordering claims.
            let statement_blocker = if let Some(blocker) = prefix_blocker {
                Some(ReferenceBlocker {
                    kind: "prior_statement",
                    ..blocker
                })
            } else if unsupported_statement {
                let blocker = ReferenceBlocker {
                    kind: "containing_statement",
                    cause: "unsupported_statement",
                    span: Some(stmt_span(statement)),
                    scope_span: owner,
                };
                prefix_blocker = Some(blocker);
                Some(blocker)
            } else {
                None
            };
            supported_prefix &= !unsupported_statement;
            declarations.extend(
                statement_declarations
                    .into_iter()
                    .map(|(name, span, kind)| (name, span, kind, supported_prefix)),
            );
            references.extend(
                statement_references
                    .into_iter()
                    .map(|(name, span)| (name, span, supported_prefix, statement_blocker)),
            );
        }
        if !unsafe_scope {
            self.eligible_scopes.insert(owner);
            self.eager_argument_candidates.extend(eager_candidates);
            declarations.sort_by_key(|(_, span, _, _)| (span.start, span.end));
            for (name, span, kind, eligible) in declarations {
                if !eligible || !Self::source_backed(source, span) {
                    continue;
                }
                let id = DefinitionId(self.definitions.len() as u32);
                self.definitions.push(ReferenceDefinition {
                    id,
                    name,
                    scope_span: owner,
                    span,
                    kind,
                });
                self.declarations.insert(span, id);
            }
        }
        for (name, span, eligible, statement_blocker) in references {
            let eligible = eligible && !unsafe_scope;
            self.occurrences.entry(span).or_insert(Occurrence {
                record: ReferenceRecord {
                    name,
                    span,
                    resolution: ReferenceResolution::Unsupported,
                    definition: None,
                    type_at_reference: None,
                    reason: Some(if eligible {
                        "not_observed"
                    } else {
                        "unsupported_scope"
                    }),
                    blocker: scope_blocker.or(statement_blocker),
                },
                owner,
                eligible,
                observed: false,
            });
        }
        // Defaults are lazy expressions, not the function's runtime contract.
        for default in defaults {
            let blocker = ReferenceBlocker {
                kind: "default_expression",
                cause: "lazy_default",
                span: Some(stmt_span(&default)),
                scope_span: owner,
            };
            self.inventory_scope(
                source,
                owner,
                &[],
                std::slice::from_ref(&default),
                true,
                Some(blocker),
            );
        }
        for (params, body, span) in functions {
            // A body can run after the enclosing prefix has ended. Its textual
            // definition position cannot make later enclosing effects safe.
            self.inventory_scope(
                source,
                span,
                &params,
                &body,
                unsafe_scope || !supported_prefix,
                scope_blocker
                    .or(prefix_blocker)
                    .map(ReferenceBlocker::inherited),
            );
        }
    }

    pub(super) fn finish(self) -> ReferenceFacts {
        let mut references: Vec<_> = self.occurrences.into_values().map(|o| o.record).collect();
        references.sort_by_key(|r| (r.span.start, r.span.end));
        let mut definitions: Vec<_> = self
            .definitions
            .into_iter()
            .filter(|d| self.installed.contains(&d.id))
            .collect();
        definitions.sort_by_key(|d| (d.span.start, d.span.end));
        ReferenceFacts {
            definitions,
            references,
        }
    }
}

// Canonical spelling is used ONLY to reject equivalent mixed spellings and
// unsupported names. The semantic lookup and provenance retain the checker's
// raw names. Escaped names need a full R decoder and are outside this subset.
fn ordinary_spelling(name: &str) -> Option<&str> {
    let quoted = name.strip_circumfix('`', '`');
    let key = quoted.unwrap_or(name);
    if key.contains('\\')
        || matches!(key, "<-" | "=" | "->" | "{" | "(" | "function")
        || (quoted.is_none() && key.contains("::"))
        || key == "..."
        || key
            .strip_prefix("..")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    {
        None
    } else {
        Some(key)
    }
}

// Nominate syntax only. Callable identity and the forcing contract are checked
// by the diagnostic walk before its existing identifier observer can capture it.
fn eager_argument_candidate(source: &str, statement: &Stmt) -> Option<(Span, Span)> {
    let Stmt::Expr(Expr::Call { func, args, span }) = statement else {
        return None;
    };
    let Expr::Ident {
        name,
        span: callee_span,
    } = func.as_ref()
    else {
        return None;
    };
    if name != "base::length" || callee_span.start != span.start {
        return None;
    }
    let [
        Arg {
            name: None,
            value:
                Expr::Ident {
                    name,
                    span: argument_span,
                },
            ..
        },
    ] = args.as_slice()
    else {
        return None;
    };
    ordinary_spelling(name)?;
    // Parentheses are erased by AST lowering. Certify the direct identifier
    // argument and reject a surrounding parenthesized expression from source.
    let before = skip_reference_trivia(source.get(callee_span.end..argument_span.start)?);
    if !skip_reference_trivia(before.strip_prefix('(')?).is_empty() {
        return None;
    }
    if skip_reference_trivia(source.get(argument_span.end..span.end)?) != ")"
        || skip_reference_trivia(source.get(span.end..)?).starts_with(')')
    {
        return None;
    }
    Some((*span, *argument_span))
}

// These slices start between source-backed AST tokens, never inside strings.
fn skip_reference_trivia(mut source: &str) -> &str {
    loop {
        source = source.trim_start();
        if !source.starts_with('#') {
            return source;
        }
        source = source.split_once('\n').map_or("", |(_, rest)| rest);
    }
}

pub(super) fn simple_value(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Logical(..)
            | Expr::Integer(..)
            | Expr::Double(..)
            | Expr::String(..)
            | Expr::Null(..)
            | Expr::Na(..)
            | Expr::Ident { .. }
            | Expr::Function { .. }
    )
}
