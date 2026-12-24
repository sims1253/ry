//! Tree-sitter-r adapter. Parses raw R source into our `ast::SourceFile`.
//!
//! Strategy: walk the tree-sitter CST and lower into our AST. Anything
//! unrecognized becomes `Expr::Unknown(span)`, never panics.

use crate::ast::*;
use crate::span::Span;
use std::num::NonZeroU16;
use std::sync::OnceLock;
use thiserror::Error;
use tree_sitter::{Language, Node, Parser, Tree, TreeCursor};

mod lexical;
mod lower;
mod strings;
mod syntax;

use lexical::*;
pub use strings::*;
use syntax::*;

/// Compact classification of `tree-sitter-r` node kinds, indexed directly by
/// `node.kind_id()` so every aliased symbol ID for the same kind string
/// (such as `arguments` across `()`, `[]`, and `[[]]`) maps to one `u8`
/// discriminant without calling `node.kind()` (`strlen` + UTF-8 check).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NodeKind {
    Other = 0,
    Program,
    BracedExpression,
    ParenthesizedExpression,
    FunctionDefinition,
    IfStatement,
    ForStatement,
    WhileStatement,
    RepeatStatement,
    BinaryOperator,
    UnaryOperator,
    ExtractOperator,
    NamespaceOperator,
    Call,
    Subset,
    Subset2,
    Arguments,
    Argument,
    Parameters,
    Parameter,
    Comma,
    Identifier,
    Dots,
    DotDotI,
    TrueKw,
    FalseKw,
    NullKw,
    Integer,
    Float,
    Nan,
    Inf,
    Complex,
    StringLit,
    Na,
    EscapeSequence,
    BreakKw,
    NextKw,
    Comment,
    Special,
    AnonLBracket2,
    AnonPipe,
}

/// Cached `tree-sitter-r` kind table and field IDs, initialized once per
/// process so CST walks dispatch on `u8` [`NodeKind`] jump tables and `u16`
/// field IDs instead of calling `node.kind()` and `child_by_field_name`.
pub(super) struct GrammarIds {
    kind_table: Box<[NodeKind]>,
    // Field IDs
    pub(super) f_open: u16,
    pub(super) f_close: u16,
    pub(super) f_body: u16,
    pub(super) f_alternative: u16,
    pub(super) f_lhs: u16,
    pub(super) f_rhs: u16,
    pub(super) f_operator: u16,
    pub(super) f_function: u16,
    pub(super) f_arguments: u16,
    pub(super) f_parameters: u16,
    pub(super) f_name: u16,
    pub(super) f_value: u16,
    pub(super) f_condition: u16,
    pub(super) f_consequence: u16,
    pub(super) f_variable: u16,
    pub(super) f_sequence: u16,
    pub(super) f_default: u16,
    pub(super) f_operand: Option<u16>,
}

impl GrammarIds {
    #[inline]
    pub(super) fn kind(&self, node: Node) -> NodeKind {
        self.kind_table
            .get(node.kind_id() as usize)
            .copied()
            .unwrap_or(NodeKind::Other)
    }
}

pub(super) fn grammar_ids() -> &'static GrammarIds {
    static IDS: OnceLock<GrammarIds> = OnceLock::new();
    IDS.get_or_init(|| {
        let lang: Language = tree_sitter_r::LANGUAGE.into();
        let count = lang.node_kind_count();
        let mut kind_table = vec![NodeKind::Other; count];
        for (id, slot) in kind_table.iter_mut().enumerate() {
            let Some(name) = lang.node_kind_for_id(id as u16) else {
                continue;
            };
            *slot = match name {
                "program" => NodeKind::Program,
                "braced_expression" => NodeKind::BracedExpression,
                "parenthesized_expression" => NodeKind::ParenthesizedExpression,
                "function_definition" => NodeKind::FunctionDefinition,
                "if_statement" => NodeKind::IfStatement,
                "for_statement" => NodeKind::ForStatement,
                "while_statement" => NodeKind::WhileStatement,
                "repeat_statement" => NodeKind::RepeatStatement,
                "binary_operator" => NodeKind::BinaryOperator,
                "unary_operator" => NodeKind::UnaryOperator,
                "extract_operator" => NodeKind::ExtractOperator,
                "namespace_operator" => NodeKind::NamespaceOperator,
                "call" => NodeKind::Call,
                "subset" => NodeKind::Subset,
                "subset2" => NodeKind::Subset2,
                "arguments" => NodeKind::Arguments,
                "argument" => NodeKind::Argument,
                "parameters" => NodeKind::Parameters,
                "parameter" => NodeKind::Parameter,
                "comma" => NodeKind::Comma,
                "identifier" => NodeKind::Identifier,
                "dots" => NodeKind::Dots,
                "dot_dot_i" => NodeKind::DotDotI,
                "true" => NodeKind::TrueKw,
                "false" => NodeKind::FalseKw,
                "null" => NodeKind::NullKw,
                "integer" => NodeKind::Integer,
                "float" => NodeKind::Float,
                "nan" => NodeKind::Nan,
                "inf" => NodeKind::Inf,
                "complex" => NodeKind::Complex,
                "string" => NodeKind::StringLit,
                "na" => NodeKind::Na,
                "escape_sequence" => NodeKind::EscapeSequence,
                "break" => NodeKind::BreakKw,
                "next" => NodeKind::NextKw,
                "comment" => NodeKind::Comment,
                "special" => NodeKind::Special,
                "[[" => NodeKind::AnonLBracket2,
                "|>" => NodeKind::AnonPipe,
                _ => NodeKind::Other,
            };
        }
        let field = |name: &str| -> u16 {
            lang.field_id_for_name(name)
                .map(NonZeroU16::get)
                .unwrap_or_else(|| panic!("missing tree-sitter-r field `{name}`"))
        };
        GrammarIds {
            kind_table: kind_table.into_boxed_slice(),
            f_open: field("open"),
            f_close: field("close"),
            f_body: field("body"),
            f_alternative: field("alternative"),
            f_lhs: field("lhs"),
            f_rhs: field("rhs"),
            f_operator: field("operator"),
            f_function: field("function"),
            f_arguments: field("arguments"),
            f_parameters: field("parameters"),
            f_name: field("name"),
            f_value: field("value"),
            f_condition: field("condition"),
            f_consequence: field("consequence"),
            f_variable: field("variable"),
            f_sequence: field("sequence"),
            f_default: field("default"),
            f_operand: lang.field_id_for_name("operand").map(NonZeroU16::get),
        }
    })
}

/// Reusable pool of tree-sitter `TreeCursor`s so recursive lowering reuses a
/// handful of C cursors across the whole file instead of allocating and
/// freeing a cursor at every call, block, and argument list.
pub(super) struct CursorPool<'t> {
    cursors: Vec<TreeCursor<'t>>,
}

impl<'t> CursorPool<'t> {
    pub(super) fn new() -> Self {
        Self {
            cursors: Vec::with_capacity(8),
        }
    }

    #[inline]
    pub(super) fn take(&mut self, node: Node<'t>) -> TreeCursor<'t> {
        match self.cursors.pop() {
            Some(mut cursor) => {
                cursor.reset(node);
                cursor
            }
            None => node.walk(),
        }
    }

    #[inline]
    pub(super) fn put(&mut self, cursor: TreeCursor<'t>) {
        self.cursors.push(cursor);
    }
}

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("tree-sitter parse error at {line}:{col}: {message}")]
    TreeSitter {
        line: usize,
        col: usize,
        message: String,
    },
    /// Source nested deeper than ry analyzes, at a depth R's parser allows,
    /// so this is not a syntax error (#887).
    #[error("not analyzed at {line}:{col}: {message}")]
    NestingLimit {
        line: usize,
        col: usize,
        message: String,
    },
}

pub struct RParser {
    parser: Parser,
}

impl RParser {
    pub fn new() -> Result<Self, ParseError> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_r::LANGUAGE.into())
            .map_err(|e| ParseError::TreeSitter {
                line: 0,
                col: 0,
                message: format!("language load failed: {}", e),
            })?;
        Ok(Self { parser })
    }

    pub fn parse(&mut self, path: &str, src: &str) -> Result<SourceFile, ParseError> {
        let (file, _) = self.parse_with_tree(path, src, None)?;
        Ok(file)
    }

    /// Parse with an old tree-sitter `Tree` for incremental re-parsing.
    /// The old tree must have been edited via `InputEdit`
    /// before calling this method. The AST is rebuilt from the new tree,
    /// but tree-sitter reuses unchanged subtrees internally.
    ///
    /// If `old_tree` is `None`, falls back to a full parse.
    pub fn parse_with_tree(
        &mut self,
        path: &str,
        src: &str,
        old_tree: Option<&Tree>,
    ) -> Result<(SourceFile, Tree), ParseError> {
        let tree = self.parse_tree(src, old_tree)?;
        let (lexical, syntax_violations, stmts, parse_errors) = {
            let root = tree.root_node();
            let ids = grammar_ids();
            // Check nesting before recursive lowering (and eventual AST drop),
            // collecting lexical facts and syntax violations in one CST pass.
            let (lexical, syntax_violations) = collect_lexical_and_syntax(root, src, ids)?;
            let mut stmts = Vec::new();
            let mut cursors = CursorPool::new();
            crate::stack::grow(|| {
                let mut cursor = cursors.take(root);
                if cursor.goto_first_child() {
                    loop {
                        let child = cursor.node();
                        if child.is_named() {
                            if ids.kind(child) == NodeKind::BracedExpression {
                                let mut inner_cursor = cursors.take(child);
                                if inner_cursor.goto_first_child() {
                                    loop {
                                        let inner = inner_cursor.node();
                                        if inner.is_named()
                                            && let Some(stmt) =
                                                self.lower_stmt(inner, src, ids, &mut cursors, 1)
                                        {
                                            stmts.push(stmt);
                                        }
                                        if !inner_cursor.goto_next_sibling() {
                                            break;
                                        }
                                    }
                                }
                                cursors.put(inner_cursor);
                            } else if let Some(stmt) =
                                self.lower_stmt(child, src, ids, &mut cursors, 1)
                            {
                                stmts.push(stmt);
                            }
                        }
                        if !cursor.goto_next_sibling() {
                            break;
                        }
                    }
                }
                cursors.put(cursor);
            });
            let parse_errors = collect_parse_errors(root);
            (lexical, syntax_violations, stmts, parse_errors)
        };
        Ok((
            SourceFile {
                path: path.to_string(),
                native_path: None,
                source: src.to_string(),
                stmts,
                parse_errors,
                input_issues: Vec::new(),
                // Invalid-UTF-8 spans come from the on-disk decoding
                // step, not tree-sitter (which only ever sees the
                // already-decoded text). The read boundary fills this in
                // for files it had to transcode.
                invalid_utf8: Vec::new(),
                // Same for the leading-BOM flag (#474): tree-sitter sees
                // only the decoded text (and parses the BOM cleanly), so
                // the read boundary decides.
                leading_bom: false,
                special_operators: lexical.special_operators,
                syntax_violations,
                comments: lexical.comments,
                function_bodies: lexical.function_bodies,
            },
            tree,
        ))
    }

    /// R's lexer skips a `#` comment byte by byte up to the newline, so a
    /// NUL inside a comment is harmless to R (#698), while tree-sitter's
    /// comment token stops at the NUL and leaves a spurious ERROR. A
    /// comment node that ends on a NUL is therefore still inside the
    /// comment as R sees it: tree-sitter re-parses a copy with those
    /// NULs blanked up to the newline. The copy keeps every byte offset,
    /// so the tree lines up with `src`. NULs that tree-sitter does not
    /// lex as comment text (code, strings) stay, as R rejects them too.
    fn parse_tree(&mut self, src: &str, old_tree: Option<&Tree>) -> Result<Tree, ParseError> {
        let mut tree = self.parse_bytes(src.as_bytes(), old_tree)?;
        if !src.contains('\0') {
            return Ok(tree);
        }
        let mut masked = src.as_bytes().to_vec();
        while blank_nuls_after_comments(tree.root_node(), &mut masked) {
            tree = self.parse_bytes(&masked, None)?;
        }
        Ok(tree)
    }

    fn parse_bytes(&mut self, src: &[u8], old_tree: Option<&Tree>) -> Result<Tree, ParseError> {
        self.parser
            .parse(src, old_tree)
            .ok_or_else(|| ParseError::TreeSitter {
                line: 0,
                col: 0,
                message: "parser returned no tree".into(),
            })
    }

    fn span(&self, n: Node) -> Span {
        let start = n.start_byte();
        let end = n.end_byte();
        let pos = n.start_position();
        // `Span::col` is tree-sitter's byte-indexed column within the
        // line; diagnostics rendering that needs a char column converts
        // per-line.
        Span::new(start, end, pos.row, pos.column)
    }
}

#[inline]
fn text_slice<'a>(n: Node, src: &'a str) -> Option<&'a str> {
    src.get(n.byte_range())
}

#[inline]
fn text(n: Node, src: &str) -> Option<String> {
    text_slice(n, src).map(String::from)
}

/// A node's span without a `&self` receiver (the free-function twin of
/// [`RParser::span`], for the lexical collection walks).
#[inline]
fn self_span(node: tree_sitter::Node) -> Span {
    let position = node.start_position();
    Span::new(
        node.start_byte(),
        node.end_byte(),
        position.row,
        position.column,
    )
}

/// Find the namespace operator token (`::` or `:::`) among a
/// `namespace_operator` node's anonymous children. Returns `None` if
/// neither token is present (malformed input).
fn namespace_op<'t>(n: Node<'t>, src: &str, scratch: &mut TreeCursor<'t>) -> Option<&'static str> {
    scratch.reset(n);
    if scratch.goto_first_child() {
        loop {
            let child = scratch.node();
            if !child.is_named()
                && let Some(t) = text_slice(child, src)
            {
                if t == ":::" {
                    return Some(":::");
                }
                if t == "::" {
                    return Some("::");
                }
            }
            if !scratch.goto_next_sibling() {
                break;
            }
        }
    }
    None
}

/// Convert a byte column within a single line to a character column.
///
/// Used by diagnostic rendering when a human-visible column is needed.
/// Only the single line containing the column is scanned, never the
/// whole file.
pub fn byte_col_to_char_col(line: &str, byte_col: usize) -> usize {
    line.char_indices()
        .take_while(|(b, _)| *b < byte_col)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> SourceFile {
        let mut p = RParser::new().expect("parser init");
        p.parse("test.R", src).expect("parse ok")
    }

    #[test]
    fn special_operator_tokens_are_collected_in_source_order() {
        // `%café%` and `%in%` are both `special` tokens; R's lexer scans
        // them raw, so the checker needs their spans for its
        // invalid-UTF-8 tolerance (#376).
        let file = parse("x <- 10 %café% 5\nz <- a %in% b\n");
        assert_eq!(
            file.special_operators,
            vec![Span::new(8, 15, 0, 8), Span::new(25, 29, 1, 7)],
            "{:?}",
            file.special_operators
        );
        // A `%` inside a string literal is string content, not a token.
        let file = parse("s <- \"50% done\"\n");
        assert!(
            file.special_operators.is_empty(),
            "{:?}",
            file.special_operators
        );
    }

    #[test]
    fn syntax_depth_limit_protects_small_stacks_and_parser_reuse() {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let mut parser = RParser::new().unwrap();
                for source in [
                    format!("{}1", "-".repeat(96)),
                    format!("{}1", "1+".repeat(96)),
                    format!("{}1{}", "f(".repeat(40), ")".repeat(40)),
                    // Argument lists do not count, so calls and subsets nest
                    // past R's 49 brackets (#887).
                    format!("{}1{}", "f(".repeat(120), ")".repeat(120)),
                    format!("x{}{}", "[x".repeat(120), "]".repeat(120)),
                    format!("x <- {}1{}", "list(a = ".repeat(120), ")".repeat(120)),
                    format!("{}1) 1", "function(a = ".repeat(120)) + &") 1".repeat(119),
                    format!("{}1{}", "{".repeat(96), "}".repeat(96)),
                    format!("{}1", "if (TRUE) ".repeat(40)),
                    format!("{}1", "function() ".repeat(40)),
                    format!("f({})", vec!["1"; 10_000].join(",")),
                    // A flat `else if` chain, in statement and value position (#696).
                    else_if_chain(1025),
                    format!("x <- {}", else_if_chain(1000)),
                    nested_else_if_chains(2, 500),
                    // Deep conditions inside a long chain.
                    format!("if ({}x{}) 0 else ", "(".repeat(100), ")".repeat(100)).repeat(1000)
                        + "1",
                    // A left-associative operator chain is as long as it
                    // is deep in the CST, but it is flat R code: the
                    // depth limit must not count it (#842).
                    format!("{}1", "1+".repeat(10_000)),
                    format!("x <- {}1", "1+".repeat(10_000)),
                    format!("x <- {}1", "1 |> identity() |> ".repeat(10_000)),
                    // Teardown is iterative too: a 100,000-term chain must
                    // not overflow the drop glue (#842).
                    format!("y <- {}1", "1+".repeat(100_000)),
                    // A user-defined infix chain lowers to nested calls.
                    format!("y <- {}1", "1 %foo% ".repeat(50_000)),
                    // Rightward assignment swaps operands, so its lowered
                    // chain nests on the other side; a call target must not
                    // divert the teardown walk.
                    format!("1{}", " -> x".repeat(50_000)),
                    format!("1{}", " -> f(1)".repeat(50_000)),
                    format!("1{}", " -> x+y".repeat(50_000)),
                    format!("y <- {}1{}", "f(".repeat(40), ")".repeat(40)),
                    // A long chain inside real nesting still fits under
                    // the nesting cap.
                    format!("if (TRUE) {}1", "1+".repeat(10_000)),
                ] {
                    let file = parser.parse("ordinary.R", &source).unwrap();
                    assert!(file.parse_errors.is_empty());
                    // Cloning re-enters `stack::grow` per node, so a long
                    // chain clones without overflowing either (#842).
                    let copy = file.stmts.clone();
                    assert_eq!(copy.len(), file.stmts.len());
                    drop(copy);
                    drop(file);
                }
                // Past the cap, more than 49 open brackets is invalid R too
                // (`contextstack overflow`); anything else is valid R that ry
                // does not analyze (#887).
                let overflow = "syntax error: contextstack overflow: R's parser nests at most 49 brackets and pending `if`s";
                let limit = "source exceeds ry's syntax nesting limit of 128";
                for (source, invalid_r) in [
                    (format!("{}1", "-".repeat(512)), false),
                    (format!("{}1{}", "f(".repeat(512), ")".repeat(512)), true),
                    (format!("{}1{}", "{".repeat(512), "}".repeat(512)), true),
                    (format!("{}1", "if (TRUE) ".repeat(512)), false),
                    (format!("{}1", "function() ".repeat(512)), false),
                    (format!("{}1", "a <- ".repeat(512)), false),
                    // 43 nested closures stay under R's bracket limit.
                    (
                        format!("{}1{}", "f <- function() { ".repeat(43), " }".repeat(43)),
                        false,
                    ),
                    // Each `[[` is two of R's brackets: 25 of them overflow,
                    // 24 parse (both past the cap through 110 unary minuses).
                    (
                        format!("{}{}1{}", "x[[".repeat(25), "-".repeat(110), "]]".repeat(25)),
                        true,
                    ),
                    (
                        format!("{}{}1{}", "x[[".repeat(24), "-".repeat(110), "]]".repeat(24)),
                        false,
                    ),
                    // Real nesting around a chain still hits the cap.
                    (format!("{}1{}", "(".repeat(200), ")".repeat(200)), true),
                    (
                        format!(
                            "{}{}1{}",
                            "f(".repeat(200),
                            "1+".repeat(100),
                            ")".repeat(200)
                        ),
                        true,
                    ),
                ] {
                    let source = format!("# before\n{source}");
                    let error = parser.parse("deep.R", &source).unwrap_err();
                    let (line, col, message, syntax_error) = match error {
                        super::ParseError::TreeSitter { line, col, message } => {
                            (line, col, message, true)
                        }
                        super::ParseError::NestingLimit { line, col, message } => {
                            (line, col, message, false)
                        }
                    };
                    assert_eq!(line, 2, "{source}");
                    assert!(col > 0 && col <= source.len(), "{source}");
                    assert_eq!(syntax_error, invalid_r, "{source}");
                    let expected = if invalid_r { overflow } else { limit };
                    assert_eq!(message, expected, "{source}");
                    let recovered = parser
                        .parse("next.R", "# retained\nx <- 1 # trailing")
                        .unwrap();
                    assert!(recovered.parse_errors.is_empty());
                    assert_eq!(recovered.stmts.len(), 1);
                    assert_eq!(recovered.comments.len(), 2);
                }
                let error = parser.parse("chain.R", &else_if_chain(1026)).unwrap_err();
                let super::ParseError::NestingLimit { col, message, .. } = error else {
                    panic!("{error}");
                };
                // The error points at the 1025th `else if` arm.
                assert_eq!(col, else_if_chain(1025).len() + " else ".len() + 1);
                assert_eq!(
                    message,
                    "source exceeds ry's limit of 1024 nested `else if` arms"
                );
                // Braces between chains do not reset the count.
                let error = parser
                    .parse("chains.R", &nested_else_if_chains(20, 999))
                    .unwrap_err();
                let super::ParseError::NestingLimit { message, .. } = error else {
                    panic!("{error}");
                };
                assert_eq!(
                    message,
                    "source exceeds ry's limit of 1024 nested `else if` arms"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    /// `if (x == 0) 0 else if (x == 1) 1 ...` with `arms` arms.
    fn else_if_chain(arms: usize) -> String {
        (1..arms).fold("if (x == 0) 0".to_string(), |chain, arm| {
            format!("{chain} else if (x == {arm}) {arm}")
        })
    }

    /// `chains` chains of `arms` arms, each nested in the previous one's
    /// braced final `else`.
    fn nested_else_if_chains(chains: usize, arms: usize) -> String {
        (0..chains).fold("0".to_string(), |inner, _| {
            format!("{} else {{ {inner} }}", else_if_chain(arms))
        })
    }

    #[test]
    fn parses_simple_assignment() {
        let f = parse("x <- 1L\n");
        assert_eq!(f.stmts.len(), 1);
    }

    #[test]
    fn comments_stay_in_metadata_without_becoming_statements() {
        let source = "# header\nx <- 1L # inline\n{ # block\nx\n# block tail\n}\nf <- function() { # function\n1L\n# function tail\n}\n";
        let file = parse(source);
        assert!(file.parse_errors.is_empty());
        assert_eq!(file.source, source);
        assert_eq!(file.stmts.len(), 3, "{:?}", file.stmts);
        let Stmt::Assign {
            value: Expr::Function { body, .. },
            ..
        } = &file.stmts[2]
        else {
            panic!("expected function assignment");
        };
        assert!(matches!(body.as_slice(), [Stmt::Expr(Expr::Integer(1, _))]));
        assert_eq!(file.comments.len(), 6);
        for comment in &file.comments {
            let line = source.lines().nth(comment.line).unwrap();
            assert_eq!(&line[comment.col..comment.col + 1], "#");
            assert_eq!(&line[comment.col + 1..], comment.body);
        }
        let only_comments = parse("# first\n# second\n");
        assert!(only_comments.stmts.is_empty());
        assert_eq!(only_comments.comments.len(), 2);
    }

    #[test]
    fn comments_inside_parentheses_do_not_replace_the_expression() {
        let file = parse(
            "x <- (\n# before\n1L\n# after\n)\ny <- list(\n# argument\n2L, z = (\n# nested\n3L\n))\n",
        );
        assert!(file.parse_errors.is_empty());
        assert!(matches!(
            &file.stmts[0],
            Stmt::Assign {
                value: Expr::Integer(1, _),
                ..
            }
        ));
        let Stmt::Assign {
            value: Expr::Call { args, .. },
            ..
        } = &file.stmts[1]
        else {
            panic!("expected list call");
        };
        assert_eq!(args.len(), 2);
        assert!(matches!(args[1].value, Expr::Integer(3, _)));
        assert_eq!(file.comments.len(), 4);
    }

    #[test]
    fn ignoring_comments_preserves_strings_and_unsupported_expressions() {
        let file = parse("'# not a comment'\n1i\n# real comment\n");
        assert!(file.parse_errors.is_empty());
        assert!(
            matches!(&file.stmts[0], Stmt::Expr(Expr::String(value, _)) if value == "# not a comment")
        );
        assert!(matches!(&file.stmts[1], Stmt::Expr(Expr::Unknown(_))));
        assert_eq!(file.stmts.len(), 2);
        assert_eq!(file.comments.len(), 1);
    }

    #[test]
    fn parses_function_def() {
        let f = parse("f <- function(x = 1L) x + 1\n");
        assert!(matches!(f.stmts.first(), Some(Stmt::Assign { .. })));
    }

    #[test]
    fn parses_if() {
        let f = parse("if (x > 0) print(x) else print(-x)\n");
        assert!(matches!(f.stmts.first(), Some(Stmt::If { .. })));
    }

    #[test]
    fn parses_call_with_named_arg() {
        let f = parse("f(x = 1L, y = 2)\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::Call { args, .. })) => {
                assert_eq!(args.len(), 2);
                assert_eq!(args[0].name.as_deref(), Some("x"));
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn parses_function_with_default_params() {
        let f = parse("f <- function(x = 1L, y = 2, z = \"a\") { x }\n");
        match f.stmts.first() {
            Some(Stmt::Assign {
                value: Expr::Function { params, .. },
                ..
            }) => {
                assert_eq!(params.len(), 3, "params: {:?}", params);
                assert_eq!(params[0].name, "x");
                assert!(
                    matches!(params[0].default, Some(Expr::Integer(1, _))),
                    "x default: {:?}",
                    params[0].default
                );
                assert_eq!(params[1].name, "y");
                assert!(
                    matches!(params[1].default, Some(Expr::Double(2.0, _))),
                    "y default: {:?}",
                    params[1].default
                );
                assert_eq!(params[2].name, "z");
                assert!(
                    matches!(&params[2].default, Some(Expr::String(s, _)) if s == "a"),
                    "z default: {:?}",
                    params[2].default
                );
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn parses_string_as_trailing_expression() {
        // Function body whose only statement is a string literal.
        let f = parse("g <- function() { \"hello\" }\n");
        match f.stmts.first() {
            Some(Stmt::Assign {
                value: Expr::Function { body, .. },
                ..
            }) => {
                assert_eq!(body.len(), 1, "body: {:?}", body);
                assert!(
                    matches!(&body[0], Stmt::Expr(Expr::String(s, _)) if s == "hello"),
                    "body[0]: {:?}",
                    body[0]
                );
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn parses_base_r_pipe() {
        // Base-R `|>` lowers to PipeNative (distinct from magrittr's
        // `%>%` so the checker can tell `_` and `.` placeholders apart).
        let f = parse("c(1, 2, 3) |> mean()\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::BinOp {
                op: BinOpKind::PipeNative,
                lhs,
                rhs,
                ..
            })) => {
                assert!(
                    matches!(lhs.as_ref(), Expr::Call { .. }),
                    "lhs should be a Call, got {:?}",
                    lhs
                );
                assert!(
                    matches!(rhs.as_ref(), Expr::Call { .. }),
                    "rhs should be a Call, got {:?}",
                    rhs
                );
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn pipe_rhs_shapes_base_r_rejects_become_syntax_violations() {
        // The two headline forms from the corpus audit: an extraction
        // whose object is not the `_` placeholder, and a bare block.
        // R 4.6 rejects both at parse time; tree-sitter accepts them, so
        // they must surface as syntax violations (RY000) instead of
        // checking clean. Messages mirror R's own parse errors.
        let f = parse("z <- c(10, 20)\n1 |> z[.]\n1 |> { . + 1 }\n");
        assert!(f.parse_errors.is_empty());
        let messages: Vec<&str> = f
            .syntax_violations
            .iter()
            .map(|v| v.message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "syntax error: function '[' not supported in RHS call of a pipe",
                "syntax error: function '{' not supported in RHS call of a pipe",
            ],
        );
        // Each violation spans exactly the offending RHS expression.
        assert_eq!(
            &f.source[f.syntax_violations[0].span.start..f.syntax_violations[0].span.end],
            "z[.]"
        );
        assert_eq!(
            &f.source[f.syntax_violations[1].span.start..f.syntax_violations[1].span.end],
            "{ . + 1 }"
        );
    }

    #[test]
    fn pipe_rhs_shapes_base_r_accepts_stay_clean() {
        // The rewriteable shapes: calls (qualified, string-headed, and
        // call-headed) plus `_`-rooted extraction chains must not be
        // flagged, nor must magrittr pipes, whose RHS is unrestricted.
        for src in [
            "x |> f(y)",
            "x |> base::f(y)",
            "x |> \"f\"(y)",
            "x |> z[[1]](y)",
            "x |> (\\(d) d)()",
            "x |> f(y = _)",
            "x |> _$a",
            "x |> _[[1]]",
            "x |> _[1]$a",
            "x %>% abs",
            "x %>% { . + 1 }",
        ] {
            let f = parse(&format!("{src}\n"));
            assert!(
                f.parse_errors.is_empty() && f.syntax_violations.is_empty(),
                "{src}: unexpected violations {:?}",
                f.syntax_violations
            );
        }
    }

    #[test]
    fn parses_magrittr_pipe() {
        // `%>%` lowers to PipeForward (same semantic as `|>` at v1).
        let f = parse("mtcars %>% subset(cyl == 4)\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::BinOp {
                op: BinOpKind::PipeForward,
                lhs,
                rhs,
                ..
            })) => {
                assert!(
                    matches!(lhs.as_ref(), Expr::Ident { name, .. } if name == "mtcars"),
                    "lhs should be Ident(\"mtcars\"), got {:?}",
                    lhs
                );
                match rhs.as_ref() {
                    Expr::Call { func, args, .. } => {
                        assert!(
                            matches!(func.as_ref(), Expr::Ident { name, .. } if name == "subset"),
                            "rhs func should be Ident(\"subset\"), got {:?}",
                            func
                        );
                        assert_eq!(args.len(), 1, "rhs args: {:?}", args);
                    }
                    other => panic!("rhs should be a Call, got {:?}", other),
                }
            }
            other => panic!("unexpected: {:?}", other),
        }
    }

    #[test]
    fn parses_magrittr_tee_pipe() {
        // `%T>%` lowers to PipeTee.
        let f = parse("x %T>% print()\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::BinOp {
                op: BinOpKind::PipeTee,
                ..
            })) => {}
            other => panic!("expected PipeTee BinOp, got {:?}", other),
        }
    }

    #[test]
    fn parses_magrittr_assign_pipe() {
        // `%<>%` lowers to PipeAssign.
        let f = parse("x %<>% abs()\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::BinOp {
                op: BinOpKind::PipeAssign,
                ..
            })) => {}
            other => panic!("expected PipeAssign BinOp, got {:?}", other),
        }
    }

    #[test]
    fn user_infix_preserves_operands_as_call() {
        // `%like%` is an arbitrary user-defined infix. Preserve its
        // operands in a call-shaped node even though its semantics are opaque.
        let f = parse("y %like% \"foo\"\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::Call { func, args, .. }))
                if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "%like%")
                    && matches!(&args[0].value, Expr::Ident { name, .. } if name == "y")
                    && matches!(&args[1].value, Expr::String(value, _) if value == "foo") => {}
            other => panic!("expected preserved `%like%` call, got {:?}", other),
        }
    }

    #[test]
    fn parses_namespace_operator_double_colon() {
        // `stats::rnorm` lowers to an `Expr::Ident` that preserves the
        // full qualified name. The checker strips the prefix for
        // typeshed lookups (so `stats::rnorm(10)` still resolves to
        // `rnorm`) and treats the bare-identifier form as an opaque
        // cross-package reference (no RY010).
        let f = parse("stats::rnorm\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::Ident { name, .. })) => {
                assert_eq!(name, "stats::rnorm", "expected ident name \"stats::rnorm\"");
            }
            other => panic!("expected Ident for `stats::rnorm`, got {:?}", other),
        }
    }

    #[test]
    fn parses_namespace_operator_triple_colon() {
        // `stats:::foobar` (triple colon, internal access) preserves
        // the `:::` operator so the original spelling round-trips.
        let f = parse("stats:::foobar\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::Ident { name, .. })) => {
                assert_eq!(
                    name, "stats:::foobar",
                    "expected ident name \"stats:::foobar\""
                );
            }
            other => panic!("expected Ident for `stats:::foobar`, got {:?}", other),
        }
    }

    #[test]
    fn parses_namespace_operator_call() {
        // `pkg::fn(args)` is parsed as a `call` whose `function` is a
        // `namespace_operator`; the func Ident carries the full
        // `pkg::fn` name and the checker strips the prefix when
        // resolving the call.
        let f = parse("stats::rnorm(10)\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::Call { func, args, .. })) => {
                assert!(
                    matches!(func.as_ref(), Expr::Ident { name, .. } if name == "stats::rnorm"),
                    "expected func Ident(\"stats::rnorm\"), got {:?}",
                    func
                );
                assert_eq!(args.len(), 1, "expected 1 arg, got {:?}", args);
            }
            other => panic!("expected Call for `stats::rnorm(10)`, got {:?}", other),
        }
    }

    #[test]
    fn parses_namespace_operator_with_string_rhs() {
        // Non-syntactic names can be reached via `pkg::"my fn"`; we
        // strip the surrounding quotes when lowering but keep the
        // package prefix in the final qualified name.
        let f = parse("base::\"my fn\"\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::Ident { name, .. })) => {
                assert_eq!(name, "base::my fn", "expected ident name \"base::my fn\"");
            }
            other => panic!("expected Ident for `base::\"my fn\"`, got {:?}", other),
        }
    }

    #[test]
    fn namespace_components_decode_r_literal_names_exactly_once() {
        for (source, expected) in [
            (r#"knitr::"opts_\x63hunk""#, "knitr::opts_chunk"),
            (r#"knitr::'opts_\u0063hunk'"#, "knitr::opts_chunk"),
            (r#"knitr::"opts_\U00000063hunk""#, "knitr::opts_chunk"),
            (r#""knitr"::"opts_\x63hunk""#, "knitr::opts_chunk"),
            (r#"r"(knitr)"::opts_chunk"#, "knitr::opts_chunk"),
            (r#"R"--[knitr]--"::r"(opts_chunk)""#, "knitr::opts_chunk"),
            (r#"r"{knitr}"::R"--{opts_chunk}--""#, "knitr::opts_chunk"),
            (r"r'(knitr)'::R'--[opts_chunk]--'", "knitr::opts_chunk"),
            (r#"r'(it's)'::r"(a'b)""#, "it's::a'b"),
            (r"knitr:::r'(opts_chunk)'", "knitr:::opts_chunk"),
            (r#"`knitr`::`opts_\x63hunk`"#, "knitr::opts_chunk"),
            (r#""r\"(knitr)\""::opts_chunk"#, "r\"(knitr)\"::opts_chunk"),
            (r#"knitr::"r\"(opts_chunk)\"""#, "knitr::r\"(opts_chunk)\""),
            (r#"base::"my\x20func""#, "base::my func"),
        ] {
            let file = parse(&format!("{source}\n"));
            match file.stmts.first() {
                Some(Stmt::Expr(Expr::Ident { name, .. })) => {
                    assert_eq!(name, expected, "{source}")
                }
                other => panic!("expected namespace identifier for {source}, got {other:?}"),
            }
        }
    }

    #[test]
    fn parses_negative_integer_literal_as_unary() {
        // `-1L` lowers to a unary minus applied to a positive integer
        // literal. Type-wise this is equivalent to a negative literal,
        // but the structure (UnaryOp(Neg, Integer(1))) must be preserved
        // so the checker can model R's unary-minus semantics.
        let f = parse("-1L\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            })) => {
                assert!(
                    matches!(expr.as_ref(), Expr::Integer(1, _)),
                    "expected Integer(1) operand, got {:?}",
                    expr
                );
            }
            other => panic!("expected UnaryOp(Neg, Integer(1)), got {:?}", other),
        }
    }

    #[test]
    fn parses_negative_double_literal_as_unary() {
        // `-3.5` lowers to UnaryOp(Neg, Double(3.5)). We assert on the
        // structure (not the exact value) since the value isn't the
        // concern -- the negation wrapping is.
        let f = parse("-3.5\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            })) => {
                assert!(
                    matches!(expr.as_ref(), Expr::Double(_, _)),
                    "expected Double operand, got {:?}",
                    expr
                );
            }
            other => panic!("expected UnaryOp(Neg, Double), got {:?}", other),
        }
    }

    #[test]
    fn unary_plus_folds_only_over_numeric_literals() {
        // `+2L` is the literal 2L, but `+TRUE` and `+x` coerce or dispatch
        // in R, so they keep the operator (#891).
        let f = parse("+2L\n+2.5\n+TRUE\n+x\n");
        assert!(
            matches!(f.stmts[0], Stmt::Expr(Expr::Integer(2, _))),
            "{:?}",
            f.stmts[0]
        );
        assert!(
            matches!(f.stmts[1], Stmt::Expr(Expr::Double(..))),
            "{:?}",
            f.stmts[1]
        );
        for stmt in &f.stmts[2..] {
            assert!(
                matches!(
                    stmt,
                    Stmt::Expr(Expr::UnaryOp {
                        op: UnaryOpKind::Pos,
                        ..
                    })
                ),
                "{stmt:?}"
            );
        }
    }

    #[test]
    fn parses_neg_colon_groups_negated_left() {
        // R's precedence gives unary `-` higher binding than the `:`
        // sequence operator, so `-1:3` is `(-1):3` (= c(-1,0,1,2,3)),
        // NOT `-(1:3)` (= c(-1,-2,-3)). This is a classic R gotcha; the
        // parser must preserve the `(-1):3` grouping.
        let f = parse("-1:3\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::BinOp {
                op: BinOpKind::Colon,
                lhs,
                rhs,
                ..
            })) => {
                // LHS must be the negated literal, not a bare literal.
                assert!(
                    matches!(
                        lhs.as_ref(),
                        Expr::UnaryOp {
                            op: UnaryOpKind::Neg,
                            ..
                        }
                    ),
                    "expected lhs UnaryOp(Neg, ..) so `:` sees -1, got {:?}",
                    lhs
                );
                // RHS must be the positive literal `3` (no negation).
                assert!(
                    matches!(rhs.as_ref(), Expr::Double(_, _)),
                    "expected rhs Double(3), got {:?}",
                    rhs
                );
            }
            other => panic!(
                "expected BinOp(Colon, UnaryOp(Neg, ..), ..) for `-1:3`, got {:?}",
                other
            ),
        }
    }

    #[test]
    fn parses_neg_paren_colon_groups_inner_seq() {
        // `-(1:3)` forces the sequence first via parens, so the negation
        // wraps the whole `1:3`. This must differ structurally from
        // `-1:3` (the previous test).
        let f = parse("-(1:3)\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            })) => {
                assert!(
                    matches!(
                        expr.as_ref(),
                        Expr::BinOp {
                            op: BinOpKind::Colon,
                            ..
                        }
                    ),
                    "expected inner BinOp(Colon, ..), got {:?}",
                    expr
                );
            }
            other => panic!("expected UnaryOp(Neg, BinOp(Colon, ..)), got {:?}", other),
        }
    }

    #[test]
    fn parses_neg_times_int_groups_negated_left() {
        // Unary minus binds tighter than `*`, so `-2L * 3L` is
        // `(-2L) * 3L`, not `-(2L * 3L)`. Either way the type is
        // integer, but the grouping must follow R.
        let f = parse("-2L * 3L\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::BinOp {
                op: BinOpKind::Mul,
                lhs,
                ..
            })) => {
                assert!(
                    matches!(
                        lhs.as_ref(),
                        Expr::UnaryOp {
                            op: UnaryOpKind::Neg,
                            ..
                        }
                    ),
                    "expected lhs UnaryOp(Neg, ..), got {:?}",
                    lhs
                );
            }
            other => panic!("expected BinOp(Mul, UnaryOp(Neg, ..), ..), got {:?}", other),
        }
    }

    #[test]
    fn parses_neg_power_binds_looser_than_pow() {
        // In R `^` binds tighter than unary `-`, so `-2^2` is `-(2^2)`
        // (= -4), NOT `(-2)^2` (= 4). The parser must reflect this.
        let f = parse("-2^2\n");
        match f.stmts.first() {
            Some(Stmt::Expr(Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            })) => {
                assert!(
                    matches!(
                        expr.as_ref(),
                        Expr::BinOp {
                            op: BinOpKind::Pow,
                            ..
                        }
                    ),
                    "expected inner BinOp(Pow, ..) so negation wraps it, got {:?}",
                    expr
                );
            }
            other => panic!("expected UnaryOp(Neg, BinOp(Pow, ..)), got {:?}", other),
        }
    }

    #[test]
    fn string_escape_sequences_are_processed() {
        use super::unquote_r_string;
        assert_eq!(unquote_r_string(r#""a\nb""#), "a\nb");
        assert_eq!(unquote_r_string(r#""\t""#), "\t");
        assert_eq!(unquote_r_string(r#""\\""#), "\\");
        assert_eq!(unquote_r_string(r#""\"""#), "\"");
        assert_eq!(unquote_r_string(r#""a\\b""#), "a\\b");
        // R rejects unknown escapes; preserve their text during tolerant recovery.
        assert_eq!(unquote_r_string(r#""\q""#), r#"\q"#);
    }

    #[test]
    fn quoted_argument_names_decode_only_proven_r_bindings() {
        use super::decode_r_quoted_name;
        assert_eq!(
            decode_r_quoted_name(r"`ren\x61med`"),
            Some("renamed".into())
        );
        assert_eq!(
            decode_r_quoted_name(r#""ren\u0061med""#),
            Some("renamed".into())
        );
        assert_eq!(
            decode_r_quoted_name(r"`ren\`amed`"),
            Some("ren`amed".into())
        );
        assert_eq!(decode_r_quoted_name(r"`ren\u0061med`"), None);
        assert_eq!(decode_r_quoted_name(r"`ren\qmed`"), None);
        assert_eq!(decode_r_quoted_name("plain"), None);
    }

    #[test]
    fn string_unicode_escapes() {
        use super::unquote_r_string;
        assert_eq!(unquote_r_string(r#""\u00e9""#), "é");
        assert_eq!(unquote_r_string(r#""\uE9""#), "é");
        assert_eq!(unquote_r_string(r#""\U1F600""#), "😀");
        assert_eq!(unquote_r_string(r#""\U00110000""#), r#"\U00110000"#);
        // A malformed escape without any hex digits remains verbatim.
        assert_eq!(unquote_r_string(r#""\uXY""#), r#"\uXY"#);
    }

    #[test]
    fn valid_r_escapes_reach_string_ast_without_byte_reencoding() {
        let cases = [
            (r#""\141""#, "a"),
            (r#""\012""#, "\n"),
            (r#""\1412""#, "a2"),
            (r#""\u{41}F""#, "AF"),
            (r#""\U{1F600}""#, "😀"),
            (r#""\uD83D\uDE00""#, "😀"),
            (r#""\u{D83D}\u{DE00}""#, "😀"),
            (r#""\U0000D83D\U0000DE00""#, "😀"),
            (r#""\uD83D\U{DE00}""#, "😀"),
            (r#""\U{D83D}\uDE00""#, "😀"),
            (r#""a\uD800\uDC00z\uDBFF\uDFFF""#, "a𐀀z\u{10FFFF}"),
            (r#""\xc3\xa9""#, "é"),
            (r#""\303\251""#, "é"),
            (r#""\`""#, "`"),
            (r#""a\ b""#, "a b"),
            ("\"a\\\nb\"", "a\nb"),
            (r#"r"(\141\u{41})""#, r"\141\u{41}"),
        ];
        let mut parser = RParser::new().unwrap();
        for (source, expected) in cases {
            let file = parser.parse("escapes.R", source).unwrap();
            assert!(file.parse_errors.is_empty(), "{source:?}");
            assert!(
                matches!(&file.stmts[0], Stmt::Expr(Expr::String(value, _)) if value == expected),
                "{source:?}: {:?}",
                file.stmts
            );
        }
    }

    #[test]
    fn unsupported_or_malformed_escapes_preserve_the_whole_inner_text() {
        for inner in [
            r"\q",
            r"\0",
            r"\400",
            r"\u{}",
            r"\u{000041}",
            r"\U{110000}",
            r"\uD800",
            r"\uDC00",
            r"\uDE00\uD83D",
            r"\uD800\u0041",
            r"\uD800x\uDC00",
            r"\uD800\n\uDC00",
            r"\uD800\uD800\uDC00",
            r"\u{D800}\u{DC00",
            r"\x41\uD83D\uDE00",
            r"\UFFFFFFFF",
            r"\n\xff",
            r"\x41\u42",
            r"\u41\101",
            "trailing\\",
            "a\\\r\nb",
        ] {
            assert_eq!(super::process_r_escapes(inner), inner);
        }
    }

    #[test]
    fn string_single_quotes_work() {
        use super::unquote_r_string;
        assert_eq!(unquote_r_string("'abc'"), "abc");
        assert_eq!(unquote_r_string(r"'a\nb'"), "a\nb");
    }

    #[test]
    fn raw_strings_skip_escape_processing() {
        use super::unquote_r_string;
        // r"(...)" -- content is literal, no escape processing.
        assert_eq!(unquote_r_string(r#"r"(a\nb)""#), r"a\nb");
        // R"(...)" (capital) likewise.
        assert_eq!(unquote_r_string(r#"R"(x)""#), "x");
        // r"[...]" bracket form.
        assert_eq!(unquote_r_string(r#"r"[literal]""#), "literal");
        // The same dash delimiter must appear after the closing bracket.
        assert_eq!(unquote_r_string(r#"R"--[knitr]--""#), "knitr");
        assert_eq!(unquote_r_string(r#"r"-(a]b)-""#), "a]b");
        assert_eq!(unquote_r_string(r#"r"{knitr}""#), "knitr");
        assert_eq!(unquote_r_string(r#"R"--{knitr}--""#), "knitr");
        // Either quote opens a raw string; the closing quote must match.
        assert_eq!(unquote_r_string(r"r'(a\nb)'"), r"a\nb");
        assert_eq!(unquote_r_string(r#"R'--[a"b]--'"#), "a\"b");
        assert_ne!(unquote_r_string(r#"r'(knitr)""#), "knitr");
    }

    #[test]
    fn string_with_embedded_quote_directive_is_not_a_suppression() {
        // A string literal value like "# noqa" must not be confused with
        // a suppression comment when the parser later reasons about it.
        // The string arm produces an Expr::String with the literal value
        // intact (escapes processed).
        let src = "x <- \"# noqa\"\n";
        let f = parse(src);
        match f.stmts.first() {
            Some(Stmt::Assign {
                value: Expr::String(s, _),
                ..
            }) => assert_eq!(s, "# noqa"),
            other => panic!("expected String assign, got {:?}", other),
        }
    }

    #[test]
    fn parse_error_spans_are_deduplicated() {
        // A broken region often surfaces as an ERROR node wrapping a
        // MISSING token at the SAME byte range, which used to emit the
        // identical `line:col` twice. The spans must be deduplicated on
        // the (start, end) byte pair.
        let f = parse("f <- function( { 1 }\n");
        assert!(
            !f.parse_errors.is_empty(),
            "expected at least one parse error"
        );
        let mut seen = std::collections::HashSet::new();
        for s in &f.parse_errors {
            assert!(
                seen.insert((s.start, s.end)),
                "duplicate parse-error span: {:?}",
                s
            );
        }
    }

    #[test]
    fn grammar_ids_cover_every_tree_sitter_r_symbol_kind() {
        let lang: Language = tree_sitter_r::LANGUAGE.into();
        let ids = grammar_ids();
        for (name, expected_kind) in [
            ("program", NodeKind::Program),
            ("braced_expression", NodeKind::BracedExpression),
            (
                "parenthesized_expression",
                NodeKind::ParenthesizedExpression,
            ),
            ("function_definition", NodeKind::FunctionDefinition),
            ("if_statement", NodeKind::IfStatement),
            ("for_statement", NodeKind::ForStatement),
            ("while_statement", NodeKind::WhileStatement),
            ("repeat_statement", NodeKind::RepeatStatement),
            ("binary_operator", NodeKind::BinaryOperator),
            ("unary_operator", NodeKind::UnaryOperator),
            ("extract_operator", NodeKind::ExtractOperator),
            ("namespace_operator", NodeKind::NamespaceOperator),
            ("call", NodeKind::Call),
            ("subset", NodeKind::Subset),
            ("subset2", NodeKind::Subset2),
            ("arguments", NodeKind::Arguments),
            ("argument", NodeKind::Argument),
            ("parameters", NodeKind::Parameters),
            ("parameter", NodeKind::Parameter),
            ("comma", NodeKind::Comma),
            ("identifier", NodeKind::Identifier),
            ("dots", NodeKind::Dots),
            ("dot_dot_i", NodeKind::DotDotI),
            ("true", NodeKind::TrueKw),
            ("false", NodeKind::FalseKw),
            ("null", NodeKind::NullKw),
            ("integer", NodeKind::Integer),
            ("float", NodeKind::Float),
            ("nan", NodeKind::Nan),
            ("inf", NodeKind::Inf),
            ("complex", NodeKind::Complex),
            ("string", NodeKind::StringLit),
            ("na", NodeKind::Na),
            ("escape_sequence", NodeKind::EscapeSequence),
            ("break", NodeKind::BreakKw),
            ("next", NodeKind::NextKw),
            ("comment", NodeKind::Comment),
            ("special", NodeKind::Special),
            ("[[", NodeKind::AnonLBracket2),
            ("|>", NodeKind::AnonPipe),
        ] {
            let matching: Vec<usize> = (0..lang.node_kind_count())
                .filter(|&id| lang.node_kind_for_id(id as u16) == Some(name))
                .collect();
            assert!(!matching.is_empty(), "missing kind `{name}`");
            for id in matching {
                assert_eq!(ids.kind_table[id], expected_kind, "{name} (id={id})");
            }
        }
    }
}
