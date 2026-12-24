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
