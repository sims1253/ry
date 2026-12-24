//! How a function captures, quotes, probes, or forces its parameters.

use super::*;

/// Precomputed mention summary over a statement slice or default expressions,
/// answering [`MentionSummary::mentions`] in O(1) for identifier hits without
/// re-walking the AST for every formal parameter.
#[derive(Default)]
struct MentionSummary<'a> {
    semantic_idents: FxSet<&'a str>,
    strings: Vec<&'a str>,
    has_wildcard_mention: bool,
    mentions_dots: bool,
}

impl<'a> MentionSummary<'a> {
    fn scan_stmts(body: &'a [Stmt]) -> Self {
        let mut summary = Self::default();
        let _ = walk_stmts(body, Walk::ALL, |node, _| -> ControlFlow<(), Descend> {
            summary.visit_node(node);
            ControlFlow::Continue(Descend::Into)
        });
        summary
    }

    fn scan_expr(&mut self, expr: &'a Expr) {
        let _ = walk_expr(expr, Walk::ALL, |node, _| -> ControlFlow<(), Descend> {
            self.visit_node(node);
            ControlFlow::Continue(Descend::Into)
        });
    }

    fn visit_node(&mut self, node: AstNode<'a>) {
        match node {
            AstNode::Expr(Expr::Ident { name, .. }) => {
                let sem = semantic_argument_name(name);
                self.semantic_idents.insert(sem);
                if sem == "..."
                    || bare_name(sem) == "...elt"
                    || is_dot_dot_number(sem)
                    || sem.contains('\\')
                {
                    self.mentions_dots = true;
                }
                if FRAME_REFLECTION.contains(&bare_name(sem)) {
                    self.has_wildcard_mention = true;
                }
            }
            AstNode::Expr(Expr::String(text, _)) => {
                let text = text.as_str();
                if FRAME_REFLECTION.contains(&text) {
                    self.has_wildcard_mention = true;
                }
                if text == "..." || interpolation_mentions_dots(text) {
                    self.mentions_dots = true;
                }
                if !text.is_empty() {
                    self.strings.push(text);
                }
            }
            AstNode::Expr(Expr::Unknown(_)) => {
                self.has_wildcard_mention = true;
            }
            AstNode::Expr(Expr::Function { params, .. })
            | AstNode::Stmt(Stmt::FunctionDef { params, .. }) => {
                for formal in params {
                    let sem = semantic_argument_name(&formal.name);
                    self.semantic_idents.insert(sem);
                    if sem == "..." {
                        self.mentions_dots = true;
                    }
                    if let Some(default) = &formal.default {
                        self.scan_expr(default);
                    }
                }
            }
            AstNode::Stmt(Stmt::For { name, .. }) => {
                let sem = semantic_argument_name(name);
                self.semantic_idents.insert(sem);
                if sem == "..." {
                    self.mentions_dots = true;
                }
            }
            _ => {}
        }
    }

    fn mentions(&self, parameter: &str) -> bool {
        if self.has_wildcard_mention {
            return true;
        }
        if parameter == "..." {
            return self.mentions_dots;
        }
        self.semantic_idents.contains(parameter)
            || self
                .strings
                .iter()
                .any(|text| mentions_word(text, parameter))
    }
}

/// Single-pass summary of a function body and its formal defaults, shared
/// across all formal parameter analyses in `record_fn` to eliminate O(P * |body|)
/// and O(P^2 * |body|) repeated AST walks.
pub(super) struct BodyParamScan<'a> {
    frame_idents: FxSet<&'a str>,
    all_raw_idents_or_for: FxSet<&'a str>,
    defaults_raw_idents_or_for: FxSet<&'a str>,
    body_mentions: MentionSummary<'a>,
    defaults_mentions: MentionSummary<'a>,
    has_any_default: bool,
    has_captures_all_arguments: bool,
    has_dispatch_call: bool,
    has_frame_bquote: bool,
    has_frame_embrace: bool,
    has_frame_promise_capture_call: bool,
    pub(super) has_any_defuse_call: bool,
}

impl<'a> BodyParamScan<'a> {
    pub(super) fn scan(
        body: &'a [Stmt],
        params: &'a [Param],
        stubs: &BTreeMap<String, Typeshed>,
    ) -> Self {
        let mut scan = Self {
            frame_idents: FxSet::default(),
            all_raw_idents_or_for: FxSet::default(),
            defaults_raw_idents_or_for: FxSet::default(),
            body_mentions: MentionSummary::default(),
            defaults_mentions: MentionSummary::default(),
            has_any_default: false,
            has_captures_all_arguments: false,
            has_dispatch_call: false,
            has_frame_bquote: false,
            has_frame_embrace: false,
            has_frame_promise_capture_call: false,
            has_any_defuse_call: false,
        };
        let _ = walk_stmts(
            body,
            Walk::ALL,
            |node, fn_depth| -> ControlFlow<(), Descend> {
                scan.body_mentions.visit_node(node);
                match node {
                    AstNode::Expr(Expr::Ident { name, .. }) => {
                        scan.all_raw_idents_or_for.insert(name.as_str());
                        if fn_depth == 0 {
                            scan.frame_idents.insert(name.as_str());
                        }
                    }
                    AstNode::Stmt(Stmt::For { name, .. }) => {
                        scan.all_raw_idents_or_for.insert(name.as_str());
                    }
                    AstNode::Expr(expr @ Expr::Call { func, .. }) => {
                        let bare = ident_name(func).map(bare_name);
                        let is_match_call = matches!(bare, Some("match.call"));
                        let is_sys_call = matches!(bare, Some("sys.call"));
                        let captures_promise = callee_may_capture_promise(func, stubs);
                        if is_match_call || captures_promise {
                            scan.has_any_defuse_call = true;
                        }
                        if fn_depth == 0 {
                            if is_match_call || is_sys_call {
                                scan.has_captures_all_arguments = true;
                            }
                            if matches!(bare, Some("bquote")) {
                                scan.has_frame_bquote = true;
                            }
                            if is_dispatch_call(expr) {
                                scan.has_dispatch_call = true;
                            }
                            if captures_promise {
                                scan.has_frame_promise_capture_call = true;
                            }
                        }
                    }
                    AstNode::Expr(Expr::Block {
                        body: block_body, ..
                    }) if fn_depth == 0
                        && !scan.has_frame_embrace
                        && embraced_symbol(block_body).is_some() =>
                    {
                        scan.has_frame_embrace = true;
                    }
                    _ => {}
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
        for formal in params {
            let Some(default) = &formal.default else {
                continue;
            };
            scan.has_any_default = true;
            let _ = walk_expr(default, Walk::ALL, |node, _| -> ControlFlow<(), Descend> {
                scan.defaults_mentions.visit_node(node);
                match node {
                    AstNode::Expr(Expr::Ident { name, .. }) => {
                        scan.defaults_raw_idents_or_for.insert(name.as_str());
                    }
                    AstNode::Stmt(Stmt::For { name, .. }) => {
                        scan.defaults_raw_idents_or_for.insert(name.as_str());
                    }
                    _ => {}
                }
                ControlFlow::Continue(Descend::Into)
            });
        }
        scan
    }

    #[inline]
    pub(super) fn has_frame_ident(&self, name: &str) -> bool {
        self.frame_idents.contains(name)
    }

    #[inline]
    pub(super) fn has_any_raw_ident(&self, name: &str) -> bool {
        self.all_raw_idents_or_for.contains(name)
    }

    #[inline]
    pub(super) fn has_frame_defuse_construct(&self) -> bool {
        self.has_frame_promise_capture_call
            || self.has_captures_all_arguments
            || self.has_frame_bquote
            || self.has_frame_embrace
    }
}

pub(super) fn parameter_is_quoted(
    body: &[Stmt],
    params: &[Param],
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    scan: &BodyParamScan<'_>,
) -> bool {
    if scan.has_captures_all_arguments {
        return true;
    }
    if !(scan.has_frame_promise_capture_call || scan.has_frame_bquote)
        || !scan.has_frame_ident(parameter)
        || !params.iter().any(|formal| formal.name == parameter)
    {
        return false;
    }
    let quotes = |statement: &Stmt| stmt_any(statement, &|e| quotes_parameter(e, parameter, stubs));
    let captures_promise = |statement: &Stmt| {
        stmt_any(statement, &|e| {
            captures_promise_parameter(e, parameter, stubs)
        })
    };
    let is_quoted = body.iter().any(quotes)
        || (parameter == "..."
            && scan.has_frame_promise_capture_call
            && body.iter().any(captures_promise));
    is_quoted
        // Promise-capture helpers only make a promise safe to pass
        // unevaluated when that promise is not also used normally in
        // this function.  This preserves eager diagnostics for mixed
        // bodies such as a capture followed by `print(x)`.
        && !(scan.has_frame_promise_capture_call
            && body.iter().any(captures_promise)
            && parameter_has_normal_use(body, parameter, stubs))
}

/// Whether the body and defaults use `parameter` only through `missing()`
/// or promise capture such as `substitute()`, so a call never forces it.
/// Unlike `parameter_is_unforced`, frame reflection and string mentions do
/// not count: a validator's `envir = rlang::current_env()` stays quiet.
/// A formal the function never mentions qualifies too.
pub(super) fn parameter_only_probed(
    body: &[Stmt],
    params: &[Param],
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    scan: &BodyParamScan<'_>,
) -> bool {
    // Alternate spellings (backticks, escapes) are not compared reliably.
    // `UseMethod()` and `standardGeneric()` force the dispatch argument.
    if parameter == "..." || parameter.contains(['`', '\\']) || scan.has_dispatch_call {
        return false;
    }
    let mut uses = ParameterUses::default();
    if scan.all_raw_idents_or_for.contains(parameter) {
        for statement in body {
            collect_parameter_uses_in_stmt(statement, parameter, stubs, &mut uses, true);
            if uses.normal {
                return false;
            }
        }
    }
    if scan.defaults_raw_idents_or_for.contains(parameter) {
        for default in params.iter().filter_map(|formal| formal.default.as_ref()) {
            collect_parameter_uses_in_expr(default, parameter, stubs, &mut uses, true);
            if uses.normal {
                return false;
            }
        }
    }
    !uses.normal
}

/// Whether the default of a sibling the body uses captures `parameter` (`q
/// = rlang::enquo(col)`) and nothing else forces it (#793). A call that
/// omits the sibling captures the actual, and one that supplies it never
/// touches the actual, so either way it is never evaluated. The body may
/// not mention `parameter` at all, which also rules out reads through a
/// string or frame reflection (`get("col")`, see [`parameter_is_unforced`]).
pub(super) fn parameter_only_captured_by_defaults(
    body: &[Stmt],
    params: &[Param],
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    scan: &BodyParamScan<'_>,
) -> bool {
    if !scan.has_any_default
        || !scan.defaults_raw_idents_or_for.contains(parameter)
        || scan.body_mentions.mentions(parameter)
    {
        return false;
    }
    let mut uses = ParameterUses::default();
    for default in params
        .iter()
        .filter(|formal| {
            formal.default.is_some()
                && formal.name != parameter
                && scan.body_mentions.mentions(&formal.name)
        })
        .filter_map(|formal| formal.default.as_ref())
    {
        collect_parameter_uses_in_expr(default, parameter, stubs, &mut uses, true);
        if uses.normal {
            return false;
        }
    }
    uses.defused && !uses.normal && parameter_only_probed(body, params, parameter, stubs, scan)
}

/// Whether no evaluation of the function can force `parameter`'s promise:
/// the name occurs nowhere in the definition (body, any default, nested
/// functions, string literals such as `get("x")` or glue templates) and
/// nothing in it can reach the frame reflectively. Purely syntactic, so a
/// formal that is forwarded, captured, tested with `missing()`, or forced
/// only on some paths is not unforced.
pub(super) fn parameter_is_unforced(parameter: &str, scan: &BodyParamScan<'_>) -> bool {
    // Alternate spellings (backticks, escapes) are not compared reliably.
    // `...` qualifies too: `..1` and `...elt()` count as mentions.
    if parameter.contains(['`', '\\']) {
        return false;
    }
    !scan.defaults_mentions.mentions(parameter) && !scan.body_mentions.mentions(parameter)
}

/// Formals that `preamble` may force: those it mentions (see
/// [`parameter_is_unforced`]), plus those a forced formal's default mentions.
pub(crate) fn formals_read_by<'a>(preamble: &[Stmt], params: &'a [Param]) -> Vec<&'a str> {
    let summary = MentionSummary::scan_stmts(preamble);
    let mut read: Vec<&str> = params
        .iter()
        .map(|formal| formal.name.as_str())
        .filter(|name| summary.mentions(name))
        .collect();
    let mut next = 0;
    while let Some(&name) = read.get(next) {
        next += 1;
        let Some(default) = params
            .iter()
            .find(|formal| formal.name == name)
            .and_then(|formal| formal.default.as_ref())
        else {
            continue;
        };
        for formal in params {
            if !read.contains(&formal.name.as_str()) && expr_mentions(default, &formal.name) {
                read.push(&formal.name);
            }
        }
    }
    read
}

pub(super) fn expr_mentions(expression: &Expr, parameter: &str) -> bool {
    walk_expr(expression, Walk::ALL, |node, _| {
        mention_step(node, parameter)
    })
    .is_break()
}

fn mention_step(node: AstNode<'_>, parameter: &str) -> ControlFlow<(), Descend> {
    let mentions = match node {
        AstNode::Expr(Expr::Ident { name, .. }) => {
            let name = semantic_argument_name(name);
            name == parameter
                // `...elt(n)` and numbered dots force a dots element.
                // Both bare and backticked `..1` are identifiers.
                // An escaped spelling may decode to `..1`.
                || (parameter == "..."
                    && (bare_name(name) == "...elt"
                        || is_dot_dot_number(name)
                        || name.contains('\\')))
                || FRAME_REFLECTION.contains(&bare_name(name))
        }
        AstNode::Expr(Expr::String(text, _)) => {
            FRAME_REFLECTION.contains(&text.as_str())
                || if parameter == "..." {
                    // Prose such as "loading..." never reads dots; a
                    // glue or cli template reads them inside `{...}`.
                    text == "..." || interpolation_mentions_dots(text)
                } else {
                    mentions_word(text, parameter)
                }
        }
        AstNode::Expr(Expr::Unknown(_)) => true,
        // The walker enters nested bodies but not their formals.
        AstNode::Expr(Expr::Function { params, .. })
        | AstNode::Stmt(Stmt::FunctionDef { params, .. }) => params.iter().any(|formal| {
            semantic_argument_name(&formal.name) == parameter
                || formal
                    .default
                    .as_ref()
                    .is_some_and(|default| expr_mentions(default, parameter))
        }),
        AstNode::Stmt(Stmt::For { name, .. }) => semantic_argument_name(name) == parameter,
        _ => false,
    };
    if mentions {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(Descend::Into)
    }
}

/// Whether an interpolation span of `text` (`{...}`, nested spans and
/// `{{...}}` included) may read dots: a `...` or `..1`-style spelling
/// between braces.
fn interpolation_mentions_dots(text: &str) -> bool {
    if !text.contains('{') || !text.contains('.') {
        return false;
    }
    let mut depth = 0usize;
    let mut span = String::new();
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ if depth > 0 => span.push(c),
            _ => {}
        }
        if depth == 0 && mentions_dots(&span) {
            return true;
        }
        if depth == 0 {
            span.clear();
        }
    }
    // An unclosed span still reads dots once glue reports the error.
    mentions_dots(&span)
}

/// Whether `text` spells a dots read: any `...` or `..1`-style name.
fn mentions_dots(text: &str) -> bool {
    text.contains("...")
        || text
            .match_indices("..")
            .any(|(start, _)| text[start + 2..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Whether `name` is a `..1`-style reference to one dots element.
fn is_dot_dot_number(name: &str) -> bool {
    name.strip_prefix("..")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `text` contains `word` delimited by non-identifier characters,
/// as a glue template or constructed lookup would spell it.
fn mentions_word(text: &str, word: &str) -> bool {
    let identifier = |c: char| c.is_alphanumeric() || c == '.' || c == '_';
    text.match_indices(word).any(|(start, _)| {
        !text[..start].chars().next_back().is_some_and(identifier)
            && !text[start + word.len()..]
                .chars()
                .next()
                .is_some_and(identifier)
    })
}

/// Generic statement walker shared by the quoting-capture predicates:
/// the shared ry-core walker in "does any expression satisfy `pred`"
/// mode. Tests `pred` at every expression node and short-circuits on
/// the first hit. Function bodies are opaque (skips `Expr::Function`
/// and `Stmt::FunctionDef` bodies): quoting inside a nested function
/// belongs to that function's own formals.
fn stmt_any(statement: &Stmt, pred: &impl Fn(&Expr) -> bool) -> bool {
    walk_stmt(
        statement,
        Walk {
            fn_bodies: false,
            ..Walk::ALL
        },
        |node, _| match node {
            AstNode::Expr(e) if pred(e) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(Descend::Into),
        },
    )
    .is_break()
}

/// Expression half of `stmt_any`. The quoting-capture predicates all
/// early-return on non-call nodes, so testing at every node is
/// equivalent to testing at call nodes alone.
fn expr_any(expression: &Expr, pred: &impl Fn(&Expr) -> bool) -> bool {
    walk_expr(
        expression,
        Walk {
            fn_bodies: false,
            ..Walk::ALL
        },
        |node, _| match node {
            AstNode::Expr(e) if pred(e) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(Descend::Into),
        },
    )
    .is_break()
}

/// Leaf predicate for `stmt_any`: the call quotes `parameter` directly
/// (`substitute(x)`, a promise-capture helper) or unquotes it inside a
/// `bquote(...)` template.
fn quotes_parameter(
    expression: &Expr,
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
) -> bool {
    let Expr::Call { func, args, .. } = expression else {
        return false;
    };
    (args.iter().any(|arg| is_parameter(&arg.value, parameter))
        && captured_arguments(func, args, stubs)
            .iter()
            .zip(args)
            .any(|(capture, arg)| *capture && is_parameter(&arg.value, parameter)))
        || (matches!(ident_name(func).map(bare_name), Some("bquote"))
            && args
                .iter()
                .any(|argument| bquote_references_parameter(&argument.value, parameter)))
}

/// Leaf predicate for `stmt_any`: the call captures `parameter`'s promise
/// without evaluating it.
fn captures_promise_parameter(
    expression: &Expr,
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
) -> bool {
    let Expr::Call { func, args, .. } = expression else {
        return false;
    };
    args.iter().any(|arg| is_parameter(&arg.value, parameter))
        && captured_arguments(func, args, stubs)
            .iter()
            .zip(args)
            .any(|(capture, arg)| *capture && is_parameter(&arg.value, parameter))
}

/// Whether any use of `parameter` in `body` reads it as an ordinary value,
/// as opposed to a quoted, defused, or promise-captured use.
fn parameter_has_normal_use(
    body: &[Stmt],
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
) -> bool {
    let mut uses = ParameterUses::default();
    for statement in body {
        collect_parameter_uses_in_stmt(statement, parameter, stubs, &mut uses, true);
        if uses.normal {
            return true;
        }
    }
    uses.normal
}

/// Cheap O(1) check whether `function` names any stub carrying
/// `EvalMode::CapturesPromise`, without matching arguments, allocating, or
/// inflating unrelated embedded stubs.
fn callee_may_capture_promise(function: &Expr, stubs: &BTreeMap<String, Typeshed>) -> bool {
    let Some(name) = ident_name(function) else {
        return false;
    };
    let captures = |signature: &FunctionSig| {
        signature
            .eval
            .values()
            .any(|mode| *mode == EvalMode::CapturesPromise)
    };
    if let Some((package, bare)) = crate::semantic_lists::rsplit_double_colon(name) {
        let package = package.trim_end_matches(':');
        if let Some(user_stub) = stubs.get(package) {
            return user_stub.functions.get(bare).is_some_and(captures);
        }
        ry_typeshed::embedded_captures_promise_packages_for(bare).contains(&package)
    } else if stubs.is_empty() {
        !ry_typeshed::embedded_captures_promise_packages_for(name).is_empty()
    } else {
        ry_typeshed::embedded_captures_promise_packages_for(name)
            .iter()
            .any(|package| !stubs.contains_key(*package))
            || stubs
                .values()
                .filter_map(|db| db.functions.get(name))
                .any(captures)
    }
}

/// Classify actuals using only the capturing formals of stub signatures.
/// `stubs` are the checker's user stubs, which replace same-named embedded
/// packages wholesale as in call checking. Bare names retain the existing
/// inventory union, without lexical resolution.
pub(crate) fn captured_arguments(
    function: &Expr,
    args: &[Arg],
    stubs: &BTreeMap<String, Typeshed>,
) -> Vec<bool> {
    let Some(name) = ident_name(function) else {
        return Vec::new();
    };
    let captures = |signature: &&FunctionSig| {
        signature
            .eval
            .values()
            .any(|mode| *mode == EvalMode::CapturesPromise)
    };
    let mut signatures = Vec::new();
    if let Some((package, bare)) = crate::semantic_lists::rsplit_double_colon(name) {
        let package = package.trim_end_matches(':');
        let typeshed = if let Some(user_stub) = stubs.get(package) {
            Some(user_stub)
        } else if ry_typeshed::embedded_captures_promise_packages_for(bare).contains(&package) {
            if package == "base" {
                ry_typeshed::load_base_cached().ok()
            } else {
                ry_typeshed::load_package(package)
            }
        } else {
            None
        };
        signatures.extend(
            typeshed
                .and_then(|db| db.functions.get(bare))
                .filter(captures),
        );
    } else if stubs.is_empty() {
        let packages = ry_typeshed::embedded_captures_promise_packages_for(name);
        if packages.is_empty() {
            return Vec::new();
        }
        let mut captured = vec![false; args.len()];
        for &package in packages {
            let typeshed = if package == "base" {
                ry_typeshed::load_base_cached().ok()
            } else {
                ry_typeshed::load_package(package)
            };
            if let Some(signature) = typeshed.and_then(|db| db.functions.get(name)) {
                capture_signature_arguments(signature, args, &mut captured);
            }
        }
        return captured;
    } else {
        for &package in ry_typeshed::embedded_captures_promise_packages_for(name) {
            if stubs.contains_key(package) {
                continue;
            }
            let typeshed = if package == "base" {
                ry_typeshed::load_base_cached().ok()
            } else {
                ry_typeshed::load_package(package)
            };
            if let Some(signature) = typeshed.and_then(|db| db.functions.get(name)) {
                signatures.push(signature);
            }
        }
        signatures.extend(
            stubs
                .values()
                .filter_map(|db| db.functions.get(name))
                .filter(captures),
        );
    }
    if signatures.is_empty() {
        return Vec::new();
    }
    let mut captured = vec![false; args.len()];
    for signature in signatures {
        capture_signature_arguments(signature, args, &mut captured);
    }
    captured
}

fn capture_signature_arguments(signature: &FunctionSig, args: &[Arg], captured: &mut [bool]) {
    if !signature
        .eval
        .values()
        .any(|mode| *mode == EvalMode::CapturesPromise)
    {
        return;
    }
    let all_capture = signature
        .params
        .iter()
        .all(|param| signature.eval.get(&param.name) == Some(&EvalMode::CapturesPromise));
    // Recovery spellings do not prove R argument names. Exact and partial
    // matching otherwise share the ordinary call matcher's occupancy map.
    if args
        .iter()
        .any(|arg| arg.name.as_deref().is_some_and(|name| name.contains('\\')))
    {
        // This does not validate escaped names. In any successful call to an
        // all-capture signature, no explicit actual can move to normal
        // evaluation. Preserve that fact without changing call diagnostics.
        if all_capture {
            for (index, arg) in args.iter().enumerate() {
                if !matches!(arg.value, Expr::Missing(_))
                    && !matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
                {
                    captured[index] = true;
                }
            }
        }
        return;
    }
    let params: Vec<_> = signature.params.iter().map(|p| p.name.as_str()).collect();
    let names: Vec<_> = args.iter().map(|a| a.name.as_deref()).collect();
    // A forwarded dots expression expands to zero or more actuals, not one
    // concrete positional slot. Match only explicit actuals here; the proof
    // below separately limits which bindings survive the unknown expansion.
    let explicit: Vec<_> = args
        .iter()
        .enumerate()
        .filter(|(_, arg)| !matches!(&arg.value, Expr::Ident { name, .. } if name == "..."))
        .map(|(index, _)| index)
        .collect();
    let matched = match_argument_names(&params, explicit.iter().map(|&index| names[index]));
    let mut param_for_arg = vec![None; args.len()];
    for (&index, formal) in explicit.iter().zip(&matched.param_for_arg) {
        param_for_arg[index] = *formal;
    }
    let end = matched.dots.unwrap_or(params.len());
    let exact: Vec<_> = params.iter().map(|p| names.contains(&Some(*p))).collect();
    // The general matcher tolerates malformed calls. A capture proof cannot
    // borrow its fallback for duplicate bindings or ambiguous partial names.
    let mut occupied = vec![false; params.len()];
    for &index in &explicit {
        let name = &names[index];
        if let Some(formal) = param_for_arg[index] {
            if occupied[formal] {
                return;
            }
            occupied[formal] = true;
        } else if matched.dots.is_none() {
            return;
        }
        if let Some(name) = name {
            if name.is_empty() {
                return;
            }
            if !params.contains(name) {
                let candidates: Vec<_> = params[..end]
                    .iter()
                    .enumerate()
                    .filter(|(i, p)| !exact[*i] && p.starts_with(name))
                    .map(|(i, _)| i)
                    .collect();
                if candidates.len() > 1
                    || candidates
                        .first()
                        .is_some_and(|formal| param_for_arg[index] != Some(*formal))
                {
                    return;
                }
            }
        }
    }
    let forwarded = args
        .iter()
        .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."));
    for (index, arg) in args.iter().enumerate() {
        // Preserve the existing blanket forwarding approximation: a wrapper's
        // `...` remains quoting when passed to a capturing dots formal. Runtime
        // names can still bind normal controls (e.g. enquos(.named=...)); the
        // boolean collected mode cannot represent that per-actual distinction.
        // Explicit control actuals are matched normally below.
        if matches!(&arg.value, Expr::Ident { name, .. } if name == "...") {
            captured[index] |= matched.dots.is_some_and(|formal| {
                signature.eval.get(params[formal]) == Some(&EvalMode::CapturesPromise)
            });
            continue;
        }
        let exact_capture = names[index].is_some_and(|name| params.contains(&name));
        // Exact tags cannot change their formal in a successful call. An
        // all-capture signature cannot move a value to an ordinary formal.
        if matches!(arg.value, Expr::Missing(_))
            || (forwarded && end != 0 && !exact_capture && !all_capture)
        {
            continue;
        }
        if let Some(formal) = param_for_arg[index].or(matched.dots) {
            captured[index] |=
                signature.eval.get(params[formal]) == Some(&EvalMode::CapturesPromise);
        }
    }
}

/// Sparse one-time inventory: only signatures with capture metadata allocate
/// an entry. Multiple packages with the same bare name retain their union;
/// each signature keeps its package so a user stub can replace it.
#[cfg(test)]
pub(super) fn promise_capture_index() -> &'static CaptureIndex {
    static INDEX: std::sync::OnceLock<CaptureIndex> = std::sync::OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index = CaptureIndex::new();
        let mut add = |package: &'static str, typeshed: &'static ry_typeshed::Typeshed| {
            for (name, signature) in &typeshed.functions {
                if signature
                    .eval
                    .values()
                    .any(|mode| *mode == EvalMode::CapturesPromise)
                {
                    index
                        .entry(name.clone())
                        .or_default()
                        .push((package, signature));
                }
            }
        };
        if let Ok(base) = ry_typeshed::load_base_cached() {
            add("base", base);
        }
        for &package in ry_typeshed::packages_with_captures_promise() {
            if let Some(typeshed) = ry_typeshed::load_package(package) {
                add(package, typeshed);
            }
        }
        index
    })
}

#[cfg(test)]
type CaptureIndex = std::collections::HashMap<String, Vec<(&'static str, &'static FunctionSig)>>;

/// Whether a `.(parameter)` unquote anywhere inside the expression —
/// including inside braced statement blocks — references `parameter`.
fn bquote_references_parameter(expression: &Expr, parameter: &str) -> bool {
    expr_any(expression, &|e| unquotes_parameter(e, parameter))
}

/// Leaf predicate for `stmt_any`: the call is a bquote unquote `.(...)`
/// applied to `parameter` directly.
fn unquotes_parameter(expression: &Expr, parameter: &str) -> bool {
    matches!(
        expression,
        Expr::Call { func, args, .. }
            if matches!(ident_name(func).map(bare_name), Some("."))
                && args
                    .iter()
                    .any(|argument| is_parameter(&argument.value, parameter))
    )
}

pub(super) fn is_parameter(expression: &Expr, parameter: &str) -> bool {
    matches!(expression, Expr::Ident { name, .. } if name == parameter)
}

/// Whether `func` is `missing`, which inspects whether a promise was
/// supplied without forcing it: its direct symbol argument is no use.
pub(crate) fn probes_promise(func: &Expr) -> bool {
    matches!(ident_name(func).map(bare_name), Some("missing"))
}
