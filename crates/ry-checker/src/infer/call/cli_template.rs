//! `cli` template interpolation checks (`{expr}` regions in format strings).

use super::*;

impl Checker {
    /// RY125 in cli templates (#570): literal template arguments to a
    /// proven cli message function have their `{...}` expression
    /// regions checked for the dimensional-call-on-function shape in
    /// the caller's lexical scope. `.envir`, masked callees, and
    /// dynamic (non-literal) strings stay silent; free names are
    /// never reported on their own.
    pub(super) fn check_cli_template(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        let (template_kind, package, from_stub_tag) = if let Some((sig, owner)) =
            self.resolve_typeshed_sig_with_package(semantic_name)
            && let Some(kind) = sig.format_template
        {
            (kind, owner.unwrap_or("base"), true)
        } else if crate::semantic_lists::is_cli_message_function(lookup_name) {
            let kind = if lookup_name == "cli_text" {
                ry_typeshed::FormatTemplateKind::CliVariadicText
            } else {
                ry_typeshed::FormatTemplateKind::CliMessage
            };
            (kind, "cli", false)
        } else {
            return;
        };
        if args.iter().any(|arg| arg.name.as_deref() == Some(".envir")) {
            return;
        }
        let qualified = Callee::parse(semantic_name).is_qualified();
        let provenance_ok = if !from_stub_tag
            || qualified
            || crate::resolve::BASE_DATABASE_PACKAGES.contains(&package)
        {
            let provenance = self.special_call_provenance(
                name,
                func,
                semantic_name,
                lookup_name,
                package,
                scope,
            );
            matches!(provenance, crate::resolve::SpecialCallProvenance::Proven)
                || (from_stub_tag
                    && matches!(provenance, crate::resolve::SpecialCallProvenance::Ordinary))
        } else {
            let quoted = format!("`{semantic_name}`");
            let package_in_scope = match self.imported_from.get(lookup_name) {
                Some(imported) => imported == package,
                None => {
                    self.bare_loaded.contains(package)
                        && self.package_may_attach_name(
                            package,
                            lookup_name,
                            crate::resolve::StubLookup::Ordinary,
                        )
                }
            };
            name == semantic_name
                && package_in_scope
                && !scope.data_mask_unknown
                && !scope.is_parameter(lookup_name)
                && !self.call_head_bound_locally(lookup_name, scope)
                && !self.literal_bindings_may_shadow_package(
                    [semantic_name, quoted.as_str()],
                    &HashSet::new(),
                    scope,
                    package,
                )
        };
        if !provenance_ok {
            return;
        }
        let mut literals: Vec<(&str, Span)> = Vec::new();
        let mut positional = 0usize;
        for arg in args {
            // Control arguments (`.frame`, `call`, `id`, ...) are not
            // templates: `id` is passed through raw by cli.
            if arg
                .name
                .as_deref()
                .is_some_and(|n| n.starts_with('.') || matches!(n, "call" | "class" | "id"))
            {
                continue;
            }
            if arg.name.is_none() {
                // A second positional string is not a template on
                // these functions: on the rlang-backed trio it falls
                // into `...` un-interpolated (binding `class` in
                // `rlang::abort`), and on the rest it binds a
                // non-text formal (`id`, `after`, ...). The
                // multi-bullet form is the `c(...)` vector in the
                // first position; `cli_text` (or `CliVariadicText`)
                // alone is variadic text.
                if positional > 0
                    && template_kind != ry_typeshed::FormatTemplateKind::CliVariadicText
                {
                    continue;
                }
                positional += 1;
            }
            self.collect_template_literals(&arg.value, scope, &mut literals);
        }
        if literals.is_empty() {
            return;
        }
        let mut hits: Vec<(String, String, Span)> = Vec::new();
        // Parser construction failure degrades the whole template
        // check uniformly, before any region is examined.
        let Ok(mut parser) = ry_core::RParser::new() else {
            return;
        };
        // cli evaluates a template's regions sequentially in one
        // environment: once a region rebinds a name, later regions no
        // longer resolve against the caller's scope and stay silent.
        let mut shadowed = false;
        for (text, span) in literals {
            if shadowed {
                break;
            }
            for (start, end) in cli_template_regions(text) {
                let region = &text[start..end];
                // Cheap gates: a region is parsed (once) only when it
                // can contain the RY125 shape or can rebind a name a
                // later region resolves. The rebind gate is textual
                // but the decision is the parse, so prose like
                // `"use x <- 1"` does not count.
                let candidate = ["ncol", "nrow", "dim"].iter().any(|n| region.contains(n));
                let may_rebind = region_may_rebind_textually(region);
                if !candidate && !may_rebind {
                    continue;
                }
                let region_span = self.template_region_span(text, span, start, end);
                if self.check_template_region(
                    &mut parser,
                    region,
                    scope,
                    region_span,
                    candidate,
                    &mut hits,
                ) {
                    shadowed = true;
                    break;
                }
            }
        }
        for (callee, subject, span) in hits {
            self.emit(
                Severity::Warning,
                span,
                "RY125",
                dimensional_message(&callee, &subject),
            );
        }
    }

    /// Literal strings that reach a cli template slot: a bare string,
    /// or the elements of a proven-base `c(...)` bullet vector.
    fn collect_template_literals<'a>(
        &self,
        expr: &'a Expr,
        scope: &Scope,
        out: &mut Vec<(&'a str, Span)>,
    ) {
        match expr {
            Expr::String(text, span) => out.push((text, *span)),
            Expr::Call { func, args, .. } => {
                let Some(callee) = callee_name(func) else {
                    return;
                };
                let semantic: &str = scope.function_alias(&callee).unwrap_or(&callee);
                let bare = crate::semantic_lists::bare_name(semantic);
                if bare == "c"
                    && matches!(
                        self.special_call_provenance(&callee, func, semantic, bare, "base", scope),
                        crate::resolve::SpecialCallProvenance::Proven
                    )
                {
                    for arg in args {
                        self.collect_template_literals(&arg.value, scope, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Source span of one interpolation region (`{` through `}`)
    /// inside a template literal. Byte offsets in the decoded text
    /// map to source offsets only when the literal contains no escape
    /// and is not a raw string; otherwise the whole literal's span is
    /// kept rather than a wrong narrower one.
    fn template_region_span(&self, text: &str, literal: Span, start: usize, end: usize) -> Span {
        let Some(source) = self.source_text(literal) else {
            return literal;
        };
        if source.contains('\\') || !(source.starts_with('"') || source.starts_with('\'')) {
            return literal;
        }
        // The region covers `{` through `}`: in text offsets the
        // brace sits at `start - 1` and the closer at `end`, so the
        // byte range is [literal.start + start, literal.start + end + 2)
        // once the opening quote is counted. Line/col key on the brace.
        let brace = start - 1;
        let before = &text[..brace];
        let newlines = before.matches('\n').count();
        let (line, col) = if newlines == 0 {
            (literal.line, literal.col + 1 + brace)
        } else {
            (
                literal.line + newlines,
                brace - before.rfind('\n').map_or(0, |pos| pos + 1),
            )
        };
        Span::new(literal.start + start, literal.start + end + 2, line, col)
    }

    /// Parse one template region as R code and record every
    /// dimensional call on a definite function it contains. Regions
    /// that do not parse, or that rebind names (assignment, `for`),
    /// are skipped: template fragments we cannot model stay silent.
    /// Returns whether the region rebinds a name, so the caller can
    /// stop checking later regions of the same template.
    fn check_template_region(
        &self,
        parser: &mut ry_core::RParser,
        region: &str,
        scope: &Scope,
        span: Span,
        collect_hits: bool,
        hits: &mut Vec<(String, String, Span)>,
    ) -> bool {
        let may_rebind_textually = region_may_rebind_textually(region);
        let Ok(file) = parser.parse("<cli-template>", region) else {
            return may_rebind_textually;
        };
        if !file.parse_errors.is_empty() {
            // An unparseable region may still rebind a name later
            // regions resolve; without a parse, a textual assignment
            // operator is treated as shadowing (conservative silence).
            return may_rebind_textually;
        }
        let mut rebinds = false;
        let mut found: Vec<(String, String, Span)> = Vec::new();
        let policy = Walk {
            assign_targets: false,
            assign_operands: false,
            dollar_args: false,
            fn_bodies: false,
            control_tests: true,
        };
        let _ = ry_core::walk::walk_stmts::<()>(&file.stmts, policy, |node, _| {
            match node {
                AstNode::Stmt(Stmt::Assign { .. } | Stmt::For { .. }) => rebinds = true,
                AstNode::Expr(Expr::BinOp {
                    op: BinOpKind::Assign | BinOpKind::SuperAssign | BinOpKind::PipeAssign,
                    ..
                }) => rebinds = true,
                AstNode::Expr(Expr::Call { func, args, .. }) => {
                    // `assign("x", ...)` rebinds in the evaluation
                    // environment just like `<-`.
                    if let Expr::Ident { name, .. } = func.as_ref()
                        && crate::semantic_lists::bare_name(semantic_argument_name(name))
                            == "assign"
                    {
                        rebinds = true;
                    }
                    // Quoted code never runs here, and data-mask calls
                    // resolve names against their mask, not this
                    // scope: neither subtree is checked.
                    if let Expr::Ident { name, .. } = func.as_ref() {
                        let bare = crate::semantic_lists::bare_name(semantic_argument_name(name));
                        if matches!(bare, "eval" | "evalq") {
                            // Evaluation in the caller's environment
                            // (the default) can rebind anything.
                            rebinds = true;
                            return ControlFlow::Continue(Descend::Skip);
                        }
                        if matches!(
                            bare,
                            "quote"
                                | "substitute"
                                | "expression"
                                | "with"
                                | "within"
                                | "transform"
                                | "subset"
                        ) {
                            return ControlFlow::Continue(Descend::Skip);
                        }
                    }
                    // Package verbs whose stub declares data-mask or
                    // quoted evaluation (dplyr::mutate and kin)
                    // resolve names against that machinery, not this
                    // scope: skip the whole subtree.
                    if let Some(callee) = callee_name(func)
                        && self.resolve_typeshed_sig_ref(&callee).is_some_and(|sig| {
                            sig.eval.values().any(|mode| {
                                matches!(
                                    mode,
                                    EvalMode::DataMask
                                        | EvalMode::TidySelect
                                        | EvalMode::QuotedExpression
                                        | EvalMode::CapturesPromise
                                )
                            })
                        })
                    {
                        return ControlFlow::Continue(Descend::Skip);
                    }
                    // Hits evaluated before any in-region rebinding
                    // are real; only later ones are suppressed.
                    if collect_hits
                        && !rebinds
                        && let Some((callee, subject, _)) =
                            self.dimensional_function_call(func, args, scope)
                    {
                        found.push((callee, subject, span));
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        });
        hits.extend(found);
        rebinds
    }
}

/// Expression regions of a cli/glue template: the contents of every
/// top-level `{...}` group that cli evaluates. `{{`/`}}` are escaped
/// literal braces, `{.class content}` markup spans contribute only
/// their nested interpolations (their own content is literal text),
/// and pluralization markers (`{?s}`, `{?a/b}`) are not expressions.
/// An unbalanced group ends the scan silently.
fn cli_template_regions(text: &str) -> Vec<(usize, usize)> {
    let mut regions = Vec::new();
    collect_template_regions(text, 0, &mut regions);
    regions
}

/// Cheap textual pre-filter for "this region might rebind a name":
/// an assignment operator (either spelling), an `assign()` call, or
/// a `for` loop variable. The parse decides; this only gates it.
fn region_may_rebind_textually(region: &str) -> bool {
    ["<-", "->", "%<>%", "=", "assign", "for"]
        .iter()
        .any(|hint| region.contains(hint))
}

fn collect_template_regions(text: &str, base: usize, regions: &mut Vec<(usize, usize)>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' if bytes.get(i + 1) == Some(&b'{') => i += 2,
            b'}' if bytes.get(i + 1) == Some(&b'}') => i += 2,
            b'{' => {
                let Some(end) = matching_brace(text, i) else {
                    return;
                };
                let inner = &text[i + 1..end];
                let trimmed = inner.trim();
                if let Some(content) = markup_span_content(trimmed) {
                    let content_offset = text
                        .substr_range(content)
                        .expect("markup span content is a slice of the template")
                        .start;
                    collect_template_regions(content, base + content_offset, regions);
                } else if !trimmed.starts_with(['?', '/']) {
                    regions.push((base + i + 1, base + end));
                }
                i = end + 1;
            }
            _ => i += 1,
        }
    }
}

/// The literal content of a cli markup span `{.class ...}` (one or
/// more leading `.class` tokens followed by whitespace), or `None`
/// when the group is an expression. A lone `{.name}` with no
/// following whitespace is not markup with content (current cli
/// errors on it outside a small compatibility list); treating it
/// as an expression region is harmless either way here.
fn markup_span_content(trimmed: &str) -> Option<&str> {
    let mut rest = trimmed;
    loop {
        let after_dot = rest.strip_prefix('.')?;
        if !after_dot
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            return None;
        }
        let token_end = after_dot
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
            .unwrap_or(after_dot.len());
        let after_token = &after_dot[token_end..];
        if after_token.is_empty() {
            // `{.name}` alone: not markup with content.
            return None;
        }
        if !after_token.starts_with(char::is_whitespace) {
            return None;
        }
        rest = after_token.trim_start();
        if !rest.starts_with('.') {
            return Some(rest);
        }
    }
}

/// Byte offset of the `}` matching the `{` at `open`, tracking nested
/// braces and skipping R strings, backtick names, and `#` comments.
/// Markup text is not R code — an apostrophe or `#` in literal prose
/// makes the string-aware scan run off the end — so on failure the
/// scan retries with plain brace counting. A fallback pairing can be
/// wrong (a `}` inside a string literal), but the extracted region
/// must still parse as R and contain the proven shape before
/// anything reports, so a wrong pairing degrades to silence.
fn matching_brace(text: &str, open: usize) -> Option<usize> {
    matching_brace_scanned(text, open, true).or_else(|| matching_brace_scanned(text, open, false))
}

fn matching_brace_scanned(text: &str, open: usize, code_aware: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'"' | b'\'' | b'`' if code_aware => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'#' if code_aware => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}
