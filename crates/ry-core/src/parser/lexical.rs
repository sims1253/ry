//! Lexical facts collected from the CST: comments, tokens, and parse errors.

use super::*;

// Keep recursive lowering within an ordinary 2 MiB Rust worker stack.
const MAX_SYNTAX_DEPTH: usize = 128;

// `else if` arms do not count toward `MAX_SYNTAX_DEPTH` but toward this cap,
// counted along the path from the root, so no path nests more than
// `MAX_SYNTAX_DEPTH + MAX_ELSE_IF_ARMS` nodes. The walks that recurse once per
// arm and use the most stack grow it on demand (`crate::stack`); the bound
// keeps the lighter ones, clone, and drop within a 2 MiB worker.
const MAX_ELSE_IF_ARMS: usize = 1024;

/// Comments, special-operator spans, and function ranges from one CST walk.
pub(super) struct LexicalNodes {
    pub(super) comments: Vec<crate::ast::Comment>,
    pub(super) special_operators: Vec<Span>,
    pub(super) function_bodies: Vec<FunctionBody>,
}

/// Reject trees deeper than `MAX_SYNTAX_DEPTH`, or with more than
/// `MAX_ELSE_IF_ARMS` nested `else if` arms, before recursive AST lowering,
/// and collect lexical nodes in the same walk.
///
/// Every `comment` node is collected in source order; its body is the text
/// AFTER the leading `#` (untrimmed). These are the ONLY lexically-real
/// comments -- a `#` that appears inside a string literal is part of the
/// string, not a comment, so the suppression parser must consume this list
/// rather than scanning source lines for `#`.
///
/// The same walk also collects the spans of `special` nodes (the
/// `%...%` user-defined operator tokens): R's lexer scans comments and
/// special-operator bodies as raw bytes without multibyte validation,
/// so the checker's invalid-UTF-8 tolerance treats both the same way.
/// Special spans are returned sorted by start offset.
///
/// It also collects every function's lexical span and any braced body span,
/// sorted by function span, so annotation readers can identify the innermost
/// owning function.
pub(super) fn collect_lexical(
    root: tree_sitter::Node,
    src: &str,
) -> Result<LexicalNodes, ParseError> {
    let mut out = Vec::new();
    let mut special = Vec::new();
    let mut bodies = Vec::new();
    // Each entry carries the open brackets on its path: a lower bound on
    // R's context-stack depth there, since R pushes one entry per bracket.
    let mut stack = vec![(root, 0_usize, 0_usize, 0_usize)];
    while let Some((node, depth, arms, brackets)) = stack.pop() {
        let brackets = brackets
            + match node.kind() {
                // R pushes one context entry per `[` of a `[[`.
                "arguments"
                    if node
                        .child_by_field_name("open")
                        .is_some_and(|open| open.kind() == "[[") =>
                {
                    2
                }
                "arguments" | "parameters" | "parenthesized_expression" | "braced_expression" => 1,
                _ => 0,
            };
        if depth > MAX_SYNTAX_DEPTH {
            let position = node.start_position();
            let (line, col) = (position.row + 1, position.column + 1);
            // Past R's own bracket limit the file is invalid R too, which
            // RY000 reports in R's words. Otherwise R parses it, and ry only
            // declines to analyze it.
            return Err(if brackets >= R_CONTEXT_STACK_SIZE {
                ParseError::TreeSitter {
                    line,
                    col,
                    message: context_stack_overflow(),
                }
            } else {
                ParseError::NestingLimit {
                    line,
                    col,
                    message: format!(
                        "source exceeds ry's syntax nesting limit of {MAX_SYNTAX_DEPTH}"
                    ),
                }
            });
        }
        if node.kind() == "comment" {
            let pos = node.start_position();
            let line = pos.row;
            let col = pos.column;
            if let Ok(full) = node.utf8_text(src.as_bytes()) {
                // Strip the leading `#` (R comments start with exactly
                // one `#`; any further `#` are part of the body).
                let body = full.trim_prefix('#').to_string();
                out.push(crate::ast::Comment { line, col, body });
            }
        } else if node.kind() == "special" {
            special.push(self_span(node));
        } else if node.kind() == "function_definition" {
            bodies.push(FunctionBody {
                function: self_span(node),
                body: node
                    .child_by_field_name("body")
                    .filter(|body| body.kind() == "braced_expression")
                    .map(self_span),
            });
        }
        // An `else if` arm is the `alternative` child of the previous
        // `if_statement`, but R code writes the chain flat, so the arm
        // keeps its parent's depth and counts toward `MAX_ELSE_IF_ARMS` instead.
        let else_if = (node.kind() == "if_statement")
            .then(|| node.child_by_field_name("alternative"))
            .flatten()
            .filter(|alt| alt.kind() == "if_statement");
        // A left-associative binary chain (`1 + 1 + ... + 1`, `x |> f() |> g()`)
        // nests one `binary_operator` per operator in the CST, though R
        // writes it flat. Lowering walks that spine iteratively, so the
        // spine keeps its parent's depth; real nesting still counts.
        let chain_lhs = (node.kind() == "binary_operator")
            .then(|| node.child_by_field_name("lhs"))
            .flatten()
            .filter(|lhs| lhs.kind() == "binary_operator");
        let mut child_cursor = node.walk();
        for child in node.children(&mut child_cursor) {
            // Argument and parameter lists are loops in lowering, not
            // recursion levels, so `f(g(x))` and `x[y[i]]` cost one level
            // per call, as `((x))` does. R stops bracket nesting at 49
            // (`contextstack overflow`), well under the cap (#887).
            if matches!(
                child.kind(),
                "arguments" | "argument" | "parameters" | "parameter"
            ) || Some(child) == chain_lhs
            {
                stack.push((child, depth, arms, brackets));
            } else if Some(child) != else_if {
                stack.push((child, depth + 1, arms, brackets));
            } else if arms < MAX_ELSE_IF_ARMS {
                stack.push((child, depth, arms + 1, brackets));
            } else {
                let position = child.start_position();
                return Err(ParseError::NestingLimit {
                    line: position.row + 1,
                    col: position.column + 1,
                    message: format!(
                        "source exceeds ry's limit of {MAX_ELSE_IF_ARMS} nested `else if` arms"
                    ),
                });
            }
        }
    }
    out.sort_by_key(|c| c.line);
    special.sort_by_key(|span| span.start);
    bodies.sort_by_key(|body| (body.function.start, body.function.end));
    Ok(LexicalNodes {
        comments: out,
        special_operators: special,
        function_bodies: bodies,
    })
}

/// Blank (to a space) every NUL between the end of a `comment` node that
/// stops on a NUL and the next newline; returns whether anything changed.
/// Each call blanks at least one NUL or returns false, so the caller's
/// re-parse loop is bounded by the NUL count.
pub(super) fn blank_nuls_after_comments(root: tree_sitter::Node, src: &mut [u8]) -> bool {
    let mut changed = false;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "comment" && src.get(node.end_byte()) == Some(&0) {
            for byte in src[node.end_byte()..]
                .iter_mut()
                .take_while(|byte| **byte != b'\n')
            {
                if *byte == 0 {
                    *byte = b' ';
                    changed = true;
                }
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    changed
}

/// Walk the parse tree and collect spans of `ERROR` and `MISSING` nodes.
///
/// tree-sitter produces a recovered tree for malformed input: regions it
/// could not parse become `ERROR` nodes, and tokens it had to insert to
/// repair the tree become `MISSING` nodes. `root.has_error()` is the cheap
/// "is anything broken" check; this function walks the tree when that is
/// true to extract the individual broken regions for per-node diagnostics.
pub(super) fn collect_parse_errors(root: tree_sitter::Node) -> Vec<Span> {
    if !root.has_error() {
        return Vec::new();
    }
    let mut out: Vec<Span> = Vec::new();
    // Pre-order DFS over ALL nodes (named and anonymous). `ERROR` and
    // `MISSING` are node kinds tree-sitter emits specially.
    let mut stack: Vec<tree_sitter::Node> = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if kind == "ERROR" || node.is_missing() {
            let start = node.start_byte();
            let end = node.end_byte().max(start);
            let pos = node.start_position();
            out.push(Span::new(start, end, pos.row, pos.column));
            // Still descend: nested ERROR/MISSING nodes get their own spans
            // so a single broken region reports each missing token once.
        }
        let mut child_cursor = node.walk();
        for child in node.children(&mut child_cursor) {
            stack.push(child);
        }
    }
    // A parent ERROR frequently wraps a MISSING token at the SAME byte
    // range (zero-width), so the raw walk reports the identical span
    // twice -- e.g. a broken file printed `1:16` for both the ERROR and
    // its missing child. Deduplicate on the (start, end) byte pair,
    // preserving a stable (row, column) order for deterministic output.
    out.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(a.end.cmp(&b.end))
            .then(a.line.cmp(&b.line))
            .then(a.col.cmp(&b.col))
    });
    out.dedup_by(|a, b| a.start == b.start && a.end == b.end);
    out
}
