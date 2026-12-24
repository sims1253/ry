//! Syntax GNU R rejects but tree-sitter-r accepts, reported as violations.

use std::borrow::Cow;

use super::*;

/// Call heads base R's parser refuses to rewrite in a native-pipe (`|>`)
/// right-hand side, even backquoted (`1 |> `+`(y)`) or spelled as a
/// string head (`1 |> "+"(y)`: R resolves string heads to symbols before
/// the pipe check). Every entry was verified against R 4.6.1
/// (`parse(text = ...)` rejects each one with "function '<name>' not
/// supported in RHS call of a pipe").
///
/// `%`-wrapped user-infix names (`%>%`, `%in%`, `%o%`), `->`, `->>`,
/// `:=`, the pipe-bind `=>` (gated by `_R_USE_PIPEBIND_` as a token, but
/// ordinary as a call head: R 4.6.1 accepts `` 1 |> `=>`(x) ``),
/// `@<-`, replacement names like `names<-`, and the backquoted reserved
/// words `else` / `in` are ordinary symbols to R's pipe rewrite and stay
/// accepted, so they are deliberately absent.
const PIPE_UNSUPPORTED_HEADS: &[&str] = &[
    // Arithmetic, unary, and sequence operators.
    "+", "-", "*", "/", "^", "!", "~", "?", ":", // Grouping and blocks.
    "(", "{", // Extraction and its replacement forms.
    "[", "[[", "$", "@", "[<-", "[[<-", "$<-", // Namespace qualification.
    "::", ":::", // Comparison and logic.
    "==", "!=", "<", "<=", ">", ">=", "&", "|", "&&", "||", // Assignment.
    "<-", "<<-", "=", // Built-in %-wrapped arithmetic (user-defined ones are fine).
    "%%", "%/%", "%*%", // Control flow, function definitions, and pipes.
    "if", "while", "for", "repeat", "function", "next", "break", "return", "|>",
];

/// R's generic pipe-RHS rejection, used whenever the RHS is not a call
/// R can rewrite.
const PIPE_NOT_A_CALL_MESSAGE: &str =
    "syntax error: the pipe operator requires a function call as RHS";

/// Incremental collector for native-pipe (`|>`) and R-parity syntax
/// violations, driven in pre-order source order from
/// [`collect_lexical_and_syntax`] so the CST is walked only once.
#[derive(Default)]
pub(super) struct SyntaxCollector {
    out: Vec<crate::ast::SyntaxViolation>,
    pipe_rhs: Vec<Span>,
    placeholders: Vec<crate::ast::SyntaxViolation>,
    context: ContextStack,
}

impl SyntaxCollector {
    pub(super) fn visit<'t>(
        &mut self,
        node: Node<'t>,
        kind: NodeKind,
        src: &str,
        ids: &GrammarIds,
        scratch: &mut TreeCursor<'t>,
    ) {
        if self.context.feed(node, kind, src) {
            self.out.push(violation(node, context_stack_overflow()));
        }
        match kind {
            NodeKind::BinaryOperator => {
                if node
                    .child_by_field_id(ids.f_operator)
                    .is_some_and(|op| ids.kind(op) == NodeKind::AnonPipe)
                    && let Some(rhs) = node.child_by_field_id(ids.f_rhs)
                    && let Some(message) = pipe_rhs_violation(rhs, src, ids, scratch)
                {
                    self.pipe_rhs.push(self_span(rhs));
                    self.out.push(violation(rhs, message));
                }
            }
            NodeKind::FunctionDefinition => {
                repeated_formals(node, src, ids, scratch, &mut self.out);
            }
            NodeKind::Program | NodeKind::BracedExpression => {
                adjacent_expressions(node, src, ids, scratch, &mut self.out);
            }
            NodeKind::Identifier => match &src[node.byte_range()] {
                // tree-sitter lexes a dangling top-level `else` (`if (a) 1`
                // on one line, `else 2` on the next) as a symbol; R never
                // accepts an unquoted `else` outside an `if`.
                "else" => self
                    .out
                    .push(misparse(node, "syntax error: unexpected 'else'")),
                "_" => {
                    // R lexes `_` as the placeholder token, never a symbol.
                    if let Some(message) = placeholder_violation(node, src, ids, scratch) {
                        self.placeholders.push(misparse(node, message));
                    }
                }
                name if name.starts_with('`') => {
                    self.out.extend(backtick_escape_violation(node, src))
                }
                _ => {}
            },
            NodeKind::EscapeSequence => {
                if let Some(message) = escape_violation(&src[node.byte_range()]) {
                    self.out.push(violation(node, message));
                }
            }
            NodeKind::Float | NodeKind::Integer | NodeKind::Complex => {
                let literal = &src[node.byte_range()];
                if exponent_without_digits(literal) {
                    self.out.push(violation(
                        node,
                        format!(
                            "syntax error: unexpected input: exponent of `{literal}` has no digits"
                        ),
                    ));
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish(mut self) -> Vec<crate::ast::SyntaxViolation> {
        // A placeholder inside a pipe RHS the shape check already rejected
        // (`x |> (_)`, `x |> f(y = _)[1]`) is the same R error; the shape
        // violation inherits the misread `_`.
        for placeholder in self.placeholders {
            let covering = self.out.iter_mut().find(|v| {
                self.pipe_rhs.contains(&v.span)
                    && v.span.start <= placeholder.span.start
                    && placeholder.span.end <= v.span.end
            });
            match covering {
                Some(shape) => shape.misparsed = true,
                None => self.out.push(placeholder),
            }
        }
        self.out.sort_by_key(|v| (v.span.start, v.span.end));
        self.out
    }
}

/// Whether `node` is the right-hand side of a native pipe `|>`.
fn is_pipe_rhs(node: Node, ids: &GrammarIds) -> bool {
    node.parent().is_some_and(|pipe| {
        ids.kind(pipe) == NodeKind::BinaryOperator
            && pipe.child_by_field_id(ids.f_rhs) == Some(node)
            && pipe
                .child_by_field_id(ids.f_operator)
                .is_some_and(|op| ids.kind(op) == NodeKind::AnonPipe)
    })
}

/// Whether R's lexer rejects the string escape `escape` (`\q`, or one that
/// encodes a NUL such as `\0`, `\x00`, `\u{0}`). tree-sitter's grammar
/// accepts a backslash before any character other than a digit, `x`,
/// `u`, or `U`, and the hex and octal forms already require digits.
fn escape_violation(escape: &str) -> Option<String> {
    let body = escape.strip_prefix('\\')?;
    let first = body.chars().next()?;
    let digits = match first {
        // R's escapes, plus a backslash-newline continuation (with or
        // without a CR before the newline).
        'n' | 'r' | 't' | 'b' | 'a' | 'f' | 'v' | '\\' | '\'' | '"' | '`' | ' ' | '\n' | '\r' => {
            return None;
        }
        '0'..='7' => {
            let value = u32::from_str_radix(body, 8).ok()?;
            if value > 0o377 {
                return Some(format!(
                    "syntax error: \\{value:o} exceeds maximum allowed octal value \\377"
                ));
            }
            value
        }
        'x' | 'u' | 'U' => u32::from_str_radix(body[1..].trim_matches(['{', '}']), 16).ok()?,
        _ => {
            return Some(format!(
                "syntax error: '\\{first}' is an unrecognized escape in character string"
            ));
        }
    };
    (digits == 0).then(|| "syntax error: nul character not allowed".to_string())
}

/// The first escape R's lexer rejects in a backticked name. R reads the
/// name with its string escapes, except that `\u` and `\U` are errors;
/// tree-sitter takes the whole name as one token and checks none of them.
fn backtick_escape_violation(name: Node, src: &str) -> Option<crate::ast::SyntaxViolation> {
    let text = &src[name.byte_range()];
    let body = text.strip_prefix('`')?.strip_suffix('`')?;
    let mut rest = body;
    while let Some(at) = rest.find('\\') {
        let escape = &rest[at..];
        let mut chars = escape[1..].chars();
        let first = chars.next()?;
        let len = match first {
            '0'..='7' | 'x' => {
                let digit = |c: &char| match first {
                    'x' => c.is_ascii_hexdigit(),
                    _ => matches!(c, '0'..='7'),
                };
                2 + chars.take(2).take_while(digit).count()
            }
            _ => 1 + first.len_utf8(),
        };
        let message = match first {
            'u' => Some("syntax error: \\uxxxx sequences not supported inside backticks".into()),
            'U' => {
                Some("syntax error: \\Uxxxxxxxx sequences not supported inside backticks".into())
            }
            'x' if len == 2 => {
                Some("syntax error: '\\x' used without hex digits in character string".into())
            }
            _ => escape_violation(&escape[..len]),
        };
        let offset = body.len() - rest.len() + at + 1;
        if let Some(message) = message {
            let start = name.start_byte() + offset;
            let before = &text[..offset];
            let line = name.start_position().row + before.matches('\n').count();
            let col = match before.rfind('\n') {
                Some(newline) => offset - newline - 1,
                None => name.start_position().column + offset,
            };
            return Some(crate::ast::SyntaxViolation {
                span: Span::new(start, start + len, line, col),
                message,
                misparsed: false,
            });
        }
        rest = &rest[at + len..];
    }
    None
}

/// Whether a decimal numeric literal ends its exponent without digits
/// (`1e`, `1e+`, `1eL`), which tree-sitter accepts and R's lexer rejects
/// as "unexpected input". Hex literals already require exponent digits.
fn exponent_without_digits(literal: &str) -> bool {
    if literal.starts_with("0x") || literal.starts_with("0X") {
        return false;
    }
    let Some(at) = literal.find(['e', 'E']) else {
        return false;
    };
    let rest = &literal[at + 1..];
    let rest = rest.trim_prefix(['+', '-']);
    !rest.starts_with(|c: char| c.is_ascii_digit())
}

/// R's `CONTEXTSTACK_SIZE` (gram.y); one slot holds the stack's base.
pub(super) const R_CONTEXT_STACK_SIZE: usize = 50;

/// A lower bound on R's lexer context stack (gram.y `contextstack`), fed
/// the file's tokens in source order. Every `(`, `[`, and `{` takes a
/// slot (`[[` two), and so does an `if` while a bracket or another
/// pending `if` is on top. A closing bracket drops the pending `if`s
/// above its opener; `else`, `,`, `;`, and a newline each drop one.
/// R keeps the `if` across a newline after an operator or an `if`
/// condition, but ry always drops it there, so this stack is never
/// deeper than R's and its overflow is always R's.
#[derive(Default)]
struct ContextStack {
    slots: Vec<u8>,
    /// End of the previous token; the gap before the next one holds the
    /// newlines and `;` the CST does not keep as nodes.
    previous_end: usize,
    /// Inside a string token, whose children are not R tokens.
    string_end: usize,
    /// R stops at its first overflow, so report once per outermost bracket.
    overflowed: bool,
}

impl ContextStack {
    /// Feed `node` if it is an R token; whether it overflows R's stack.
    fn feed(&mut self, node: Node, kind: NodeKind, src: &str) -> bool {
        let is_token = kind == NodeKind::StringLit
            || (node.child_count() == 0
                && kind != NodeKind::Comment
                && !node.byte_range().is_empty());
        if !is_token || node.start_byte() < self.string_end {
            return false;
        }
        if kind == NodeKind::StringLit {
            self.string_end = node.end_byte();
        }
        // Brackets, keywords, and commas; names and literals only end a gap.
        let punctuation = !node.is_named() || kind == NodeKind::Comma;
        let text = &src[node.byte_range()];
        if self.slots.last() == Some(&b'i') {
            let ends_if = punctuation && matches!(text, ")" | "]" | "}" | "]]" | "," | "else");
            let gap = &src[self.previous_end..node.start_byte()];
            if gap
                .as_bytes()
                .iter()
                .any(|&b| b == b'\n' || b == b'\r' || b == b';')
            {
                let mut newline = false;
                // `parse(file = ...)` reads a lone CR as a line end too.
                for line in gap.split_inclusive(['\n', '\r']) {
                    // A gap holds no strings, so `#` starts a comment.
                    let code = line.split('#').next().unwrap_or_default();
                    for _ in code.matches(';') {
                        if std::mem::take(&mut newline) {
                            self.end_if();
                        }
                        self.end_if();
                    }
                    newline |= line.ends_with(['\n', '\r']);
                }
                // R drops a pending `if` itself before these tokens.
                if newline && !ends_if {
                    self.end_if();
                }
            }
        }
        self.previous_end = node.end_byte();
        if !punctuation {
            return false;
        }
        let overflow = match text {
            "(" | "[" | "{" => self.push(text.as_bytes()[0]),
            "[[" => self.push(b'[') | self.push(b'['),
            "if" if matches!(self.slots.last(), Some(b'(' | b'[' | b'{' | b'i')) => self.push(b'i'),
            ")" | "]" | "}" => {
                self.close();
                false
            }
            "]]" => {
                self.close();
                self.close();
                false
            }
            "," | "else" => {
                self.end_if();
                false
            }
            _ => false,
        };
        if self.slots.is_empty() {
            self.overflowed = false;
        }
        let report = overflow && !self.overflowed;
        self.overflowed |= overflow;
        report
    }

    fn push(&mut self, slot: u8) -> bool {
        self.slots.push(slot);
        self.slots.len() == R_CONTEXT_STACK_SIZE
    }

    fn end_if(&mut self) {
        if self.slots.last() == Some(&b'i') {
            self.slots.pop();
        }
    }

    fn close(&mut self) {
        while self.slots.last() == Some(&b'i') {
            self.slots.pop();
        }
        self.slots.pop();
    }
}

pub(super) fn context_stack_overflow() -> String {
    format!(
        "syntax error: contextstack overflow: R's parser nests at most {} brackets and pending `if`s",
        R_CONTEXT_STACK_SIZE - 1
    )
}

fn violation(node: Node, message: impl Into<String>) -> crate::ast::SyntaxViolation {
    crate::ast::SyntaxViolation {
        span: self_span(node),
        message: message.into(),
        misparsed: false,
    }
}

fn misparse(node: Node, message: impl Into<String>) -> crate::ast::SyntaxViolation {
    crate::ast::SyntaxViolation {
        misparsed: true,
        ..violation(node, message)
    }
}

/// R rejects a function whose formals repeat a name (`function(x, x)`,
/// `\(x, `x`)`, `function(..., ...)`): "repeated formal argument 'x'".
fn repeated_formals<'t>(
    function: Node<'t>,
    src: &str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
    out: &mut Vec<crate::ast::SyntaxViolation>,
) {
    let Some(parameters) = function.child_by_field_id(ids.f_parameters) else {
        return;
    };
    let mut seen: Vec<&str> = Vec::new();
    scratch.reset(parameters);
    if scratch.goto_first_child() {
        loop {
            let parameter = scratch.node();
            if parameter.is_named()
                && let Some(name) = parameter.child_by_field_id(ids.f_name)
                && let Some(raw) = text_slice(name, src)
            {
                let formal = raw.strip_circumfix('`', '`').unwrap_or(raw);
                if seen.contains(&formal) {
                    out.push(violation(
                        name,
                        format!("syntax error: repeated formal argument '{formal}'"),
                    ));
                } else {
                    seen.push(formal);
                }
            }
            if !scratch.goto_next_sibling() {
                break;
            }
        }
    }
}

/// R separates the expressions of a file or `{` block with a newline or
/// `;`. tree-sitter accepts `fjkdsfa 2` as two expressions, so flag each
/// expression that starts on the line its predecessor ended on with
/// nothing but blanks between them, naming the token R stops at.
fn adjacent_expressions<'t>(
    parent: Node<'t>,
    src: &str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
    out: &mut Vec<crate::ast::SyntaxViolation>,
) {
    scratch.reset(parent);
    let mut prev: Option<Node<'t>> = None;
    if scratch.goto_first_child() {
        loop {
            let child = scratch.node();
            if child.is_named() && ids.kind(child) != NodeKind::Comment {
                if let Some(before) = prev
                    && !src.as_bytes()[before.end_byte()..child.start_byte()]
                        .iter()
                        .any(|&b| b == b'\n' || b == b'\r' || b == b';')
                    && !is_bare_else(before, src, ids)
                    && !is_bare_else(child, src, ids)
                {
                    out.push(misparse(
                        child,
                        format!(
                            "syntax error: unexpected {}",
                            unexpected_token(child, src, ids)
                        ),
                    ));
                }
                prev = Some(child);
            }
            if !scratch.goto_next_sibling() {
                break;
            }
        }
    }
}

fn is_bare_else(node: Node, src: &str, ids: &GrammarIds) -> bool {
    ids.kind(node) == NodeKind::Identifier && text_slice(node, src) == Some("else")
}

/// R's name for the first token of `node` in an "unexpected ..." error.
fn unexpected_token(node: Node, src: &str, ids: &GrammarIds) -> String {
    let mut node = node;
    loop {
        match ids.kind(node) {
            NodeKind::Identifier | NodeKind::Dots | NodeKind::DotDotI => {
                return "symbol".to_string();
            }
            NodeKind::Float
            | NodeKind::Integer
            | NodeKind::Complex
            | NodeKind::TrueKw
            | NodeKind::FalseKw
            | NodeKind::Inf
            | NodeKind::Nan
            | NodeKind::Na => return "numeric constant".to_string(),
            NodeKind::StringLit => return "string constant".to_string(),
            _ => {}
        }
        match node.child(0) {
            Some(first) => node = first,
            None => return format!("'{}'", src[node.byte_range()].replace('\\', "\\\\")),
        }
    }
}

/// Where base R accepts the native-pipe placeholder `_`: as the value of
/// a named argument of the call on a `|>` right-hand side (once per
/// call), or as the root of an extraction chain that is the whole RHS
/// (`x |> _$a`, `` x |> `[[`(_, 1) ``, R 4.3+). R rejects every other `_` at parse time; the
/// messages mirror R 4.6.1's.
fn placeholder_violation<'t>(
    node: Node<'t>,
    src: &str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
) -> Option<&'static str> {
    let mut top = node;
    while let Some(up) = extraction_parent(top, src, ids, scratch) {
        top = up;
    }
    if top != node {
        if is_pipe_rhs(top, ids) {
            return None;
        }
        if let Some(call) = top.parent()
            && ids.kind(call) == NodeKind::Call
            && call.child_by_field_id(ids.f_function) == Some(top)
            && is_pipe_rhs(call, ids)
        {
            return Some("syntax error: pipe placeholder cannot be used in the RHS function");
        }
    }
    let parent = node.parent()?;
    if top == node
        && ids.kind(parent) == NodeKind::Argument
        && parent.child_by_field_id(ids.f_value) == Some(node)
    {
        let arguments = parent.parent()?;
        let in_pipe_call = arguments.parent().is_some_and(|call| {
            ids.kind(call) == NodeKind::Call
                && call.child_by_field_id(ids.f_arguments) == Some(arguments)
                && is_pipe_rhs(call, ids)
        });
        if !in_pipe_call {
            return Some("syntax error: invalid use of pipe placeholder");
        }
        // R checks the count before the argument name.
        scratch.reset(arguments);
        if scratch.goto_first_child() {
            loop {
                let arg = scratch.node();
                if arg.is_named() {
                    if arg == parent {
                        break;
                    }
                    if is_placeholder_argument(arg, src, ids) {
                        return Some("syntax error: pipe placeholder may only appear once");
                    }
                }
                if !scratch.goto_next_sibling() {
                    break;
                }
            }
        }
        return parent
            .child_by_field_id(ids.f_name)
            .is_none()
            .then_some("syntax error: pipe placeholder can only be used as a named argument");
    }
    Some("syntax error: invalid use of pipe placeholder")
}

/// Whether the native-pipe RHS `rhs` violates base R's rewrite
/// restrictions, returning the diagnostic message if so. Every message
/// mirrors what R 4.6.1 itself prints for the same input.
fn pipe_rhs_violation<'t>(
    rhs: Node<'t>,
    src: &str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
) -> Option<String> {
    match ids.kind(rhs) {
        // Extraction calls. Accepted only when the chain is rooted at
        // the `_` placeholder (`_[1]`, `_$a`, `_[[i]]$b`); a backquoted
        // `` `_` `` does not count (R rejects `` x |> `_`[1] `` too).
        NodeKind::Subset | NodeKind::Subset2 | NodeKind::ExtractOperator => {
            let root = extraction_root_identifier(rhs, src, ids, scratch);
            if root == Some("_") {
                return None;
            }
            // A root that merely starts with `_` (e.g. `_x[1]`) trips an
            // artifact of R 4.3+'s placeholder lexing in pipe RHS: R
            // rejects it with the generic message instead of naming the
            // extractor (pre-4.3 R named `[`; a backquoted `` `_x` ``
            // still gets the named message). Mirror R 4.6.
            if root.is_some_and(|name| name.starts_with('_')) {
                return Some(PIPE_NOT_A_CALL_MESSAGE.to_string());
            }
            let op = match ids.kind(rhs) {
                NodeKind::Subset => "[",
                NodeKind::Subset2 => "[[",
                // `@` and `$` share the extract_operator kind; recover
                // the operator text, defaulting to `$` on the malformed
                // shapes that cannot occur in an error-free tree.
                _ => rhs
                    .child_by_field_id(ids.f_operator)
                    .and_then(|op| text_slice(op, src))
                    .unwrap_or("$"),
            };
            Some(unsupported_pipe_head_message(op))
        }
        // Calls: rejected when the head is a syntactically special name,
        // however it is spelled. R resolves both backquoted heads
        // (`x |> `while`(z)`) and string heads (`x |> "while"(z)`) to a
        // symbol before the pipe check, so both spellings are consulted
        // against the same table (`1 |> "+"(y)` is rejected; ordinary
        // names like `"sqrt"()` stay accepted). Any non-name head shape
        // is fine, including namespace-qualified names, parenthesized
        // expressions, and calls/extractions (`x |> z[[1]](y)`).
        NodeKind::Call => {
            // R substitutes the `_` placeholder before it checks the head,
            // so `` x |> `+`(e1 = _, e2 = 1) `` and `` x |> `[[`(_, "en") ``
            // (R's own AST for `_[["en"]]`) are valid R; moranajp ships
            // both. The placeholder checks cover a misplaced `_`.
            if extraction_root_identifier(rhs, src, ids, scratch) == Some("_")
                || call_has_placeholder_argument(rhs, src, ids, scratch)
            {
                return None;
            }
            let name = call_head_name(rhs, src, ids)?;
            PIPE_UNSUPPORTED_HEADS
                .contains(&name.as_ref())
                .then(|| unsupported_pipe_head_message(&name))
        }
        // Unary operators bind tighter than `|>` in both parsers, and
        // R's error names the operator (`1 |> -x` -> "function '-'
        // not supported...").
        NodeKind::UnaryOperator => {
            let op = rhs
                .child_by_field_id(ids.f_operator)
                .and_then(|op| text_slice(op, src))?;
            if PIPE_UNSUPPORTED_HEADS.contains(&op) {
                Some(unsupported_pipe_head_message(op))
            } else {
                Some(PIPE_NOT_A_CALL_MESSAGE.to_string())
            }
        }
        // Binary operators: only `^` (with its `**` spelling) and `:`
        // bind tighter than `|>`, and R's error names them
        // (`1 |> f()^2`, `1 |> 1:2`). Every other binary operator wraps
        // the pipe instead, so if one still lands in RHS position R's
        // own message for it is the generic one (verified for `*`,
        // `%%`, `%in%`, comparisons, and assignments).
        NodeKind::BinaryOperator => {
            let op = rhs
                .child_by_field_id(ids.f_operator)
                .and_then(|op| text_slice(op, src))?;
            let op = if op == "**" { "^" } else { op };
            if matches!(op, "^" | ":") {
                Some(unsupported_pipe_head_message(op))
            } else {
                Some(PIPE_NOT_A_CALL_MESSAGE.to_string())
            }
        }
        // In R's AST a block is a call to `{`, a lambda is a call to
        // `function`, parens are a call to `(`, and the control
        // keywords and `::`/`:::` are calls by those names; R's own
        // errors name the function, so mirror them.
        NodeKind::BracedExpression => Some(unsupported_pipe_head_message("{")),
        NodeKind::FunctionDefinition => Some(unsupported_pipe_head_message("function")),
        NodeKind::ParenthesizedExpression => Some(unsupported_pipe_head_message("(")),
        NodeKind::IfStatement => Some(unsupported_pipe_head_message("if")),
        NodeKind::WhileStatement => Some(unsupported_pipe_head_message("while")),
        NodeKind::ForStatement => Some(unsupported_pipe_head_message("for")),
        NodeKind::RepeatStatement => Some(unsupported_pipe_head_message("repeat")),
        NodeKind::NamespaceOperator => Some(unsupported_pipe_head_message(
            namespace_op(rhs, src, scratch).unwrap_or("::"),
        )),
        // Every other expression shape (symbols, literals, operators)
        // is not a call R can rewrite.
        _ => Some(PIPE_NOT_A_CALL_MESSAGE.to_string()),
    }
}

/// Whether one of `call`'s arguments is a bare `_`.
fn call_has_placeholder_argument<'t>(
    call: Node<'t>,
    src: &str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
) -> bool {
    let Some(arguments) = call.child_by_field_id(ids.f_arguments) else {
        return false;
    };
    scratch.reset(arguments);
    if scratch.goto_first_child() {
        loop {
            let arg = scratch.node();
            if arg.is_named() && is_placeholder_argument(arg, src, ids) {
                return true;
            }
            if !scratch.goto_next_sibling() {
                break;
            }
        }
    }
    false
}

/// Whether the `argument` node `arg` passes a bare `_` as its value.
fn is_placeholder_argument(arg: Node, src: &str, ids: &GrammarIds) -> bool {
    arg.child_by_field_id(ids.f_value).is_some_and(|value| {
        ids.kind(value) == NodeKind::Identifier && &src[value.byte_range()] == "_"
    })
}

/// The R-parity message for a rejected pipe-RHS call head.
fn unsupported_pipe_head_message(name: &str) -> String {
    format!("syntax error: function '{name}' not supported in RHS call of a pipe")
}

/// Walk an extraction chain down to its root operand and return the
/// root's raw identifier text when that root is an identifier:
/// `subset`/`subset2` chain via their `function` field,
/// `extract_operator` via `lhs` (`_$a$b` is `extract(extract(_, a), b)`),
/// and a call spelling an extractor (`` `[[`(_, 1) ``) via its first
/// argument.
fn extraction_root_identifier<'a, 't>(
    node: Node<'t>,
    src: &'a str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
) -> Option<&'a str> {
    let mut node = node;
    loop {
        node = match ids.kind(node) {
            NodeKind::ExtractOperator => node.child_by_field_id(ids.f_lhs)?,
            NodeKind::Subset | NodeKind::Subset2 => node.child_by_field_id(ids.f_function)?,
            NodeKind::Call if is_extractor_call(node, src, ids) => {
                first_argument_value(node, ids, scratch)?
            }
            NodeKind::Identifier => return text_slice(node, src),
            _ => return None,
        };
    }
}

/// The extraction node whose object is `node`, if any: the inverse step
/// of [`extraction_root_identifier`].
fn extraction_parent<'t>(
    node: Node<'t>,
    src: &str,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
) -> Option<Node<'t>> {
    let parent = node.parent()?;
    match ids.kind(parent) {
        NodeKind::ExtractOperator => {
            (parent.child_by_field_id(ids.f_lhs) == Some(node)).then_some(parent)
        }
        NodeKind::Subset | NodeKind::Subset2 => {
            (parent.child_by_field_id(ids.f_function) == Some(node)).then_some(parent)
        }
        NodeKind::Argument => {
            let call = parent.parent()?.parent()?;
            (ids.kind(call) == NodeKind::Call
                && is_extractor_call(call, src, ids)
                && first_argument_value(call, ids, scratch) == Some(node))
            .then_some(call)
        }
        _ => None,
    }
}

/// The name a call's head spells: an identifier, backquoted or not, or a
/// string, which R's parser turns into a symbol.
fn call_head_name<'a>(call: Node, src: &'a str, ids: &GrammarIds) -> Option<Cow<'a, str>> {
    let func = call.child_by_field_id(ids.f_function)?;
    match ids.kind(func) {
        NodeKind::Identifier => Some(Cow::Borrowed(text_slice(func, src)?.trim_matches('`'))),
        NodeKind::StringLit => Some(Cow::Owned(unquote_r_string(text_slice(func, src)?))),
        _ => None,
    }
}

/// Whether `node` is a call spelling an extractor (`` `[`(x, 1) ``,
/// `"$"(x, a)`), which R's AST does not tell apart from `x[1]` or `x$a`.
fn is_extractor_call(node: Node, src: &str, ids: &GrammarIds) -> bool {
    ids.kind(node) == NodeKind::Call
        && call_head_name(node, src, ids)
            .is_some_and(|name| matches!(name.as_ref(), "[" | "[[" | "$" | "@"))
}

/// The value of a call's first argument, named or not, as R's pipe
/// rewrite reads it for an extractor call.
fn first_argument_value<'t>(
    call: Node<'t>,
    ids: &GrammarIds,
    scratch: &mut TreeCursor<'t>,
) -> Option<Node<'t>> {
    let arguments = call.child_by_field_id(ids.f_arguments)?;
    scratch.reset(arguments);
    if scratch.goto_first_child() {
        loop {
            let child = scratch.node();
            if child.is_named() && ids.kind(child) == NodeKind::Argument {
                return child.child_by_field_id(ids.f_value);
            }
            if !scratch.goto_next_sibling() {
                break;
            }
        }
    }
    None
}
