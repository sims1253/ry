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

struct WalkFrame {
    depth: usize,
    arms: usize,
    brackets: usize,
    else_if_id: Option<usize>,
    chain_lhs_id: Option<usize>,
}

/// Reject trees deeper than `MAX_SYNTAX_DEPTH`, or with more than
/// `MAX_ELSE_IF_ARMS` nested `else if` arms, before recursive AST lowering,
/// and collect lexical nodes and syntax violations in the same single-cursor
/// pre-order CST walk.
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
pub(super) fn collect_lexical_and_syntax(
    root: tree_sitter::Node,
    src: &str,
    ids: &GrammarIds,
) -> Result<(LexicalNodes, Vec<crate::ast::SyntaxViolation>), ParseError> {
    let mut out = Vec::new();
    let mut special = Vec::new();
    let mut bodies = Vec::new();
    // Pipe-shape and syntax validation is skipped on recovered trees: the
    // ERROR / MISSING regions already emit RY000, and node shapes inside a
    // recovered tree cannot be trusted to reflect what R's parser would have
    // seen.
    let mut syntax = (!root.has_error()).then(SyntaxCollector::default);
    let mut cursor = root.walk();
    let mut scratch = root.walk();
    let mut frames: Vec<WalkFrame> = Vec::with_capacity(64);

    'walk: loop {
        let node = cursor.node();
        let kind = ids.kind(node);

        let (depth, arms, parent_brackets) = match frames.last() {
            None => (0, 0, 0),
            Some(parent) => {
                // Argument and parameter lists are loops in lowering, not
                // recursion levels, so `f(g(x))` and `x[y[i]]` cost one level
                // per call, as `((x))` does. R stops bracket nesting at 49
                // (`contextstack overflow`), well under the cap (#887).
                if matches!(
                    kind,
                    NodeKind::Arguments
                        | NodeKind::Argument
                        | NodeKind::Parameters
                        | NodeKind::Parameter
                ) || parent.chain_lhs_id == Some(node.id())
                {
                    (parent.depth, parent.arms, parent.brackets)
                } else if parent.else_if_id == Some(node.id()) {
                    if parent.arms < MAX_ELSE_IF_ARMS {
                        (parent.depth, parent.arms + 1, parent.brackets)
                    } else {
                        let position = node.start_position();
                        return Err(ParseError::NestingLimit {
                            line: position.row + 1,
                            col: position.column + 1,
                            message: format!(
                                "source exceeds ry's limit of {MAX_ELSE_IF_ARMS} nested `else if` arms"
                            ),
                        });
                    }
                } else {
                    (parent.depth + 1, parent.arms, parent.brackets)
                }
            }
        };

        // Each frame carries the open brackets on its path: a lower bound on
        // R's context-stack depth there, since R pushes one entry per bracket.
        let brackets = parent_brackets
            + match kind {
                // R pushes one context entry per `[` of a `[[`.
                NodeKind::Arguments
                    if node
                        .child_by_field_id(ids.f_open)
                        .is_some_and(|open| ids.kind(open) == NodeKind::AnonLBracket2) =>
                {
                    2
                }
                NodeKind::Arguments
                | NodeKind::Parameters
                | NodeKind::ParenthesizedExpression
                | NodeKind::BracedExpression => 1,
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

        match kind {
            NodeKind::Comment => {
                let pos = node.start_position();
                let line = pos.row;
                let col = pos.column;
                if let Some(full) = text_slice(node, src) {
                    // Strip the leading `#` (R comments start with exactly
                    // one `#`; any further `#` are part of the body).
                    let body = full.trim_prefix('#').to_string();
                    out.push(crate::ast::Comment { line, col, body });
                }
            }
            NodeKind::Special => special.push(self_span(node)),
            NodeKind::FunctionDefinition => bodies.push(FunctionBody {
                function: self_span(node),
                body: node
                    .child_by_field_id(ids.f_body)
                    .filter(|body| ids.kind(*body) == NodeKind::BracedExpression)
                    .map(self_span),
            }),
            _ => {}
        }

        if let Some(collector) = syntax.as_mut() {
            collector.visit(node, kind, src, ids, &mut scratch);
        }

        if cursor.goto_first_child() {
            // An `else if` arm is the `alternative` child of the previous
            // `if_statement`, but R code writes the chain flat, so the arm
            // keeps its parent's depth and counts toward `MAX_ELSE_IF_ARMS` instead.
            let else_if_id = if kind == NodeKind::IfStatement {
                node.child_by_field_id(ids.f_alternative)
                    .filter(|alt| ids.kind(*alt) == NodeKind::IfStatement)
                    .map(|alt| alt.id())
            } else {
                None
            };
            // A left-associative binary chain (`1 + 1 + ... + 1`, `x |> f() |> g()`)
            // nests one `binary_operator` per operator in the CST, though R
            // writes it flat. Lowering walks that spine iteratively, so the
            // spine keeps its parent's depth; real nesting still counts.
            let chain_lhs_id = if kind == NodeKind::BinaryOperator {
                node.child_by_field_id(ids.f_lhs)
                    .filter(|lhs| ids.kind(*lhs) == NodeKind::BinaryOperator)
                    .map(|lhs| lhs.id())
            } else {
                None
            };
            frames.push(WalkFrame {
                depth,
                arms,
                brackets,
                else_if_id,
                chain_lhs_id,
            });
            continue 'walk;
        }

        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
            frames.pop();
        }
    }

    if !out.is_sorted_by_key(|c| c.line) {
        out.sort_by_key(|c| c.line);
    }
    if !special.is_sorted_by_key(|span| span.start) {
        special.sort_by_key(|span| span.start);
    }
    if !bodies.is_sorted_by_key(|body| (body.function.start, body.function.end)) {
        bodies.sort_by_key(|body| (body.function.start, body.function.end));
    }
    let violations = syntax.map_or_else(Vec::new, SyntaxCollector::finish);
    Ok((
        LexicalNodes {
            comments: out,
            special_operators: special,
            function_bodies: bodies,
        },
        violations,
    ))
}

/// Blank (to a space) every NUL between the end of a `comment` node that
/// stops on a NUL and the next newline; returns whether anything changed.
/// Each call blanks at least one NUL or returns false, so the caller's
/// re-parse loop is bounded by the NUL count.
pub(super) fn blank_nuls_after_comments(root: tree_sitter::Node, src: &mut [u8]) -> bool {
    let ids = grammar_ids();
    let mut changed = false;
    let mut cursor = root.walk();
    'walk: loop {
        let node = cursor.node();
        if ids.kind(node) == NodeKind::Comment && src.get(node.end_byte()) == Some(&0) {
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
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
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
    let mut cursor = root.walk();
    'walk: loop {
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            let start = node.start_byte();
            let end = node.end_byte().max(start);
            let pos = node.start_position();
            out.push(Span::new(start, end, pos.row, pos.column));
            // Still descend: nested ERROR/MISSING nodes get their own spans
            // so a single broken region reports each missing token once.
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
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
