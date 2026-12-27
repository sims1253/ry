//! Parser correctness regression tests.
//!
//! Each test pins a past parser bug so it cannot return.

use ry_core::RParser;
use ry_core::ast::{BinOpKind, Expr, Stmt};

fn parse(src: &str) -> ry_core::ast::SourceFile {
    let mut p = RParser::new().expect("parser init");
    p.parse("parser_correctness.R", src).expect("parse")
}

#[test]
fn slot_and_dollar_extraction_preserve_their_operator() {
    use ry_core::ast::IndexKind;
    for (source, expected) in [
        ("x@value", IndexKind::Slot),
        ("x@`.Data`", IndexKind::Slot),
        ("x@\"value\"", IndexKind::Slot),
        ("x$value", IndexKind::Dollar),
    ] {
        let file = parse(source);
        assert!(file.parse_errors.is_empty());
        assert!(
            matches!(&file.stmts[..], [Stmt::Expr(Expr::Index { kind, .. })] if *kind == expected)
        );
    }
}

#[test]
fn malformed_subset_brackets_still_have_parse_errors() {
    for source in [
        "x[[1]",
        "x[[1] # no second bracket",
        "x[[1] )",
        "x[[1] ] ]",
        "x[ [1]]",
        "x[y[[2]",
        "x[[y[2]",
        "x[[y[2]]",
        "x[[1];]",
        "x[[1] + ]",
    ] {
        assert!(!parse(source).parse_errors.is_empty(), "{source:?}");
    }
}

/// Regression: `<<-` was once unrecognized (the lowering matched the
/// string `"<<"`, but tree-sitter-r emits `<<-`). A super-assignment must lower to
/// `Stmt::Assign` (or otherwise be recognized as a super-assignment), not be
/// dropped or mis-lowered.
#[test]
fn super_assignment_is_recognized() {
    let file = parse("x <<- 1\n");
    let kinds: Vec<&Stmt> = file.stmts.iter().collect();
    assert!(
        kinds.iter().any(|s| matches!(s, Stmt::Assign { .. })),
        "x <<- 1 must lower to a Stmt::Assign (super-assignment); got {:?}",
        file.stmts
    );
    // And specifically: the assignment must be a *super*-assignment, not a
    // plain one. The current bug lowers `<<` to `BinOpKind::Assign`.
    let is_super = file.stmts.iter().any(|s| match s {
        Stmt::Assign { value, .. } => matches!(
            value,
            Expr::BinOp {
                op: BinOpKind::SuperAssign,
                ..
            }
        ),
        _ => false,
    });
    assert!(
        is_super,
        "x <<- 1 must be recognized as SuperAssign; got {:?}",
        file.stmts
    );
}

#[test]
fn statement_level_walrus_bind_is_recognized() {
    let file = parse("Person := new_class()\nPerson\n");
    assert!(
        matches!(
            file.stmts.first(),
            Some(Stmt::Assign {
                target: Expr::Ident { name, .. },
                ..
            }) if name == "Person"
        ),
        "bare statement-level := must introduce its identifier: {:?}",
        file.stmts
    );
}

#[test]
fn nested_walrus_expression_is_not_plain_assignment() {
    let file = parse("mutate(df, !!name := value)\n");
    assert!(
        file.stmts
            .iter()
            .all(|statement| !matches!(statement, Stmt::Assign { .. })),
        "tidy-eval := inside a call must not become a top-level assignment: {:?}",
        file.stmts
    );
}

/// Regression: `**` was once mapped to `Mul`. In R
/// `**` is `^` (power), so it must lower to `BinOpKind::Pow`.
#[test]
fn star_star_is_pow() {
    let file = parse("2 ** 3\n");
    let pow = file.stmts.iter().any(|s| match s {
        Stmt::Expr(Expr::BinOp { op, .. }) => *op == BinOpKind::Pow,
        _ => false,
    });
    assert!(pow, "2 ** 3 must lower to Pow; got {:?}", file.stmts);
}

/// Unsupported numeric spellings must not drop their enclosing statement.
#[test]
fn failed_integer_literal_does_not_drop_statement() {
    let file = parse("n <- 0x1p2L\nm <- n + 1\n");
    assert_eq!(
        file.stmts.len(),
        2,
        "both statements must be preserved; got {:?}",
        file.stmts
    );
    assert!(matches!(
        &file.stmts[0],
        Stmt::Assign {
            value: Expr::Unknown(_),
            ..
        }
    ));
}

#[test]
fn integer_suffix_uses_r_storage_range_and_value() {
    for (source, expected) in [
        ("1e5L", 100000),
        ("0x10L", 16),
        ("2147483647L", 2147483647),
        ("1.0L", 1),
    ] {
        let file = parse(source);
        assert!(
            matches!(&file.stmts[..], [Stmt::Expr(Expr::Integer(value, _))] if *value == expected),
            "{source}: {:?}",
            file.stmts
        );
    }
    for (source, expected) in [
        ("2147483648L", 2147483648.0),
        ("9007199254740993L", 9007199254740992.0),
        ("1.5L", 1.5),
        ("0x80000000L", 2147483648.0),
        ("1e100L", 1e100),
    ] {
        let file = parse(source);
        assert!(
            matches!(&file.stmts[..], [Stmt::Expr(Expr::Double(value, _))] if *value == expected),
            "{source}: {:?}",
            file.stmts
        );
    }
}

/// Regression: `lower_braced_as_stmt` keeps
/// only the last statement of a top-level `{ ... }` block. All statements
/// must be preserved.
#[test]
fn top_level_braced_block_preserves_all_statements() {
    let file = parse("{ a <- 1\nb <- 2\n}\n");
    // Either two separate top-level statements, or a single block carrying
    // both. Today only the last survives; this asserts both are kept.
    let count = file
        .stmts
        .iter()
        .map(|s| match s {
            Stmt::Assign { .. } => 1,
            _ => 0,
        })
        .sum::<usize>();
    assert_eq!(
        count, 2,
        "top-level {{ a <- 1; b <- 2 }} must preserve both assignments; got {:?}",
        file.stmts
    );
}

#[test]
fn user_infix_preserves_operator_and_operands() {
    let file = parse("left %custom% right\n");
    assert!(
        matches!(
            file.stmts.first(),
            Some(Stmt::Expr(Expr::Call { func, args, .. }))
                if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "%custom%")
                    && matches!(&args[0].value, Expr::Ident { name, .. } if name == "left")
                    && matches!(&args[1].value, Expr::Ident { name, .. } if name == "right")
        ),
        "user infix operands must survive lowering: {:?}",
        file.stmts
    );
}

/// Regression for the UTF-8 boundary panic in `lower_namespace`.
///
/// When the RHS of a `::`/`:::` node is a string token whose last byte
/// falls inside a multi-byte character (e.g. an unterminated string with
/// a multibyte char), the slice `raw[1..raw.len() - 1]` panics because
/// `raw.len() - 1` is not a char boundary.  The companion
/// `unquote_r_string` already walks back to the nearest char boundary
/// for the identical class of input; this test verifies `lower_namespace`
/// does the same.
#[test]
fn namespace_string_rhs_multibyte_no_panic() {
    let mut p = ry_core::RParser::new().expect("parser init");
    // Input: `a::"\nÿ` — a namespace operator whose RHS is a string
    // containing a backslash-n escape followed by the two-byte UTF-8
    // character ÿ (U+00FF), with no closing quote.  Tree-sitter
    // produces a `string` node whose raw text is `"\nÿ` (5 bytes);
    // `raw.len() - 1` = 4 lands inside ÿ (bytes 3–4), causing a panic.
    let src = "a::\"\\nÿ";
    let file = p
        .parse("utf8_boundary.R", src)
        .expect("parse must not panic");
    // The parser must return a result, not panic.  The exact AST for
    // malformed input may vary; we only assert no panic here.
    assert!(
        !file.stmts.is_empty(),
        "parser must produce at least one statement"
    );
}

/// Well-formed multibyte namespace strings produce the correct name.
#[test]
fn namespace_string_rhs_multibyte_well_formed() {
    let file = parse("pkg::\"ÿ\"\n");
    assert!(
        file.stmts
            .iter()
            .any(|s| matches!(s, Stmt::Expr(Expr::Ident { name, .. }) if name == "pkg::ÿ")),
        "pkg::\"ÿ\" must produce Ident {{ name: \"pkg::ÿ\" }}; got {:?}",
        file.stmts
    );
}

/// Minimized fuzz crash input — three-byte UTF-8 character in
/// an unterminated namespace string RHS.
#[test]
fn namespace_string_rhs_three_byte_unterminated_no_panic() {
    let mut p = ry_core::RParser::new().expect("parser init");
    // `\n` (backslash-n) followed by 中 (U+4E2D, three bytes 0xE4 0xB8 0xAD).
    let src = "a::\"\\n中";
    let file = p
        .parse("utf8_boundary.R", src)
        .expect("parse must not panic");
    assert!(
        !file.stmts.is_empty(),
        "parser must produce at least one statement"
    );
}

/// Four-byte UTF-8 character (emoji) in an unterminated
/// namespace string RHS must not panic either.
#[test]
fn namespace_string_rhs_four_byte_unterminated_no_panic() {
    let mut p = ry_core::RParser::new().expect("parser init");
    // `\n` followed by 😀 (U+1F600, four bytes 0xF0 0x9F 0x98 0x80).
    let src = "a::\"\\n😀";
    let file = p
        .parse("utf8_boundary.R", src)
        .expect("parse must not panic");
    assert!(
        !file.stmts.is_empty(),
        "parser must produce at least one statement"
    );
}

#[test]
fn omitted_actuals_preserve_every_position_and_name() {
    for (source, expected) in [
        ("f()", vec![]),
        ("f(,)", vec![(None, true), (None, true)]),
        (
            "f(1L,,3L)",
            vec![(None, false), (None, true), (None, false)],
        ),
        ("f(a=,b=2L)", vec![(Some("a"), true), (Some("b"), false)]),
        (
            "f(,,a,,b,,)",
            vec![
                (None, true),
                (None, true),
                (None, false),
                (None, true),
                (None, false),
                (None, true),
                (None, true),
            ],
        ),
        (
            "f(# before\n, # between\na= # named\n, # after\n)",
            vec![(None, true), (Some("a"), true), (None, true)],
        ),
        (
            "f(g(1L,2L), 'a,b',)",
            vec![(None, false), (None, false), (None, true)],
        ),
        (
            "f(`a b`=, 'quoted'=)",
            vec![(Some("a b"), true), (Some("quoted"), true)],
        ),
    ] {
        let file = parse(source);
        assert!(
            file.parse_errors.is_empty(),
            "{source}: {:?}",
            file.parse_errors
        );
        let [Stmt::Expr(Expr::Call { args, .. })] = file.stmts.as_slice() else {
            panic!("{source}: {:?}", file.stmts)
        };
        let actual: Vec<_> = args
            .iter()
            .map(|arg| (arg.name.as_deref(), matches!(arg.value, Expr::Missing(_))))
            .collect();
        assert_eq!(actual, expected, "{source}");
        for arg in args {
            assert!(arg.span.start <= arg.span.end && arg.span.end <= source.len());
            assert!(
                source.is_char_boundary(arg.span.start) && source.is_char_boundary(arg.span.end)
            );
        }
    }
}

#[test]
fn missing_subscripts_use_the_same_slots_without_duplicate_padding() {
    for (source, expected) in [
        ("x[]", vec![]),
        ("x[,j]", vec![true, false]),
        ("x[i,]", vec![false, true]),
        ("x[,,drop=FALSE]", vec![true, true, false]),
        ("x[,g('a,b'),]", vec![true, false, true]),
        ("x[[,]]", vec![true, true]),
    ] {
        let file = parse(source);
        let [Stmt::Expr(Expr::Index { args, .. })] = file.stmts.as_slice() else {
            panic!("{source}: {:?}", file.stmts)
        };
        assert_eq!(
            args.iter()
                .map(|arg| matches!(arg.value, Expr::Missing(_)))
                .collect::<Vec<_>>(),
            expected,
            "{source}"
        );
    }
}

#[test]
fn unsupported_actual_values_are_not_missing() {
    let file = parse("f(a=1i,b=)");
    let [Stmt::Expr(Expr::Call { args, .. })] = file.stmts.as_slice() else {
        panic!("{:?}", file.stmts)
    };
    assert!(matches!(args[0].value, Expr::Unknown(_)));
    assert!(matches!(args[1].value, Expr::Missing(_)));
    assert_eq!(args[0].name.as_deref(), Some("a"));
    assert_eq!(args[1].name.as_deref(), Some("b"));
}

/// The native-pipe (`|>`) right-hand-side matrix, verified form by form
/// against R 4.6.1's parser (`Rscript -e 'parse(text = "...")'`). R
/// implements `|>` as a syntax transformation and only rewrites
///
///   * a call whose function is not syntactically special, and
///   * an extraction chain rooted at the `_` placeholder (R 4.3+).
///
/// tree-sitter's grammar accepts every shape below, so the rejected
/// forms must surface as `syntax_violations` (RY000) instead of
/// checking clean. The `_`-placeholder discipline (unnamed, nested, or
/// repeated `_` inside the call) is R 4.2+-specific and intentionally
/// not flagged here; those forms appear as accepted expectations only.
#[test]
fn native_pipe_rhs_matrix_matches_base_r() {
    let accepted = [
        // Plain, string-headed, and namespace-qualified calls.
        "1 |> sqrt()",
        "1 |> f(y)",
        "1 |> f(.)",
        "1 |> f(y, .)",
        "1 |> base::sqrt()",
        "1 |> base:::sqrt()",
        "1 |> \"sqrt\"()",
        "1 |> f(y, ...)",
        // Calls headed by calls, extractions, and parenthesized
        // expressions (including the documented lambda idiom).
        "1 |> f(y)(z)",
        "1 |> f(y)(z)(w)",
        "1 |> z[[1]](x)",
        "1 |> z[1](x)",
        "1 |> z$x(y)",
        "1 |> (\\(d) d)()",
        "1 |> (function(d) d)()",
        // The named `_` placeholder (R 4.2+).
        "1 |> f(x = _)",
        "1 |> f(y, x = _)",
        "1 |> list(x = _)",
        // Extraction chains rooted at `_` (R 4.3+).
        "1 |> _[1]",
        "1 |> _[[1]]",
        "1 |> _[1, 2]",
        "1 |> _[x > 1]",
        "1 |> _$a",
        "1 |> _@a",
        "1 |> _$a$b",
        "1 |> _[[1]][2]",
        "1 |> _[1]$a",
        "1 |> _$a[1]",
        // Backquoted ordinary (non-special) heads stay calls. The
        // pipe-bind `=>` is gated by `_R_USE_PIPEBIND_` as a token but
        // is an ordinary call head: R 4.6.1 accepts `` 1 |> `=>`(x) ``.
        "1 |> `f`(y)",
        "1 |> `names<-`(z, 1)",
        "1 |> `%>%`(a, b)",
        "1 |> `:=`(a, b)",
        "1 |> `=>`(x)",
        "1 |> `=>`(x, y)",
        "1 |> `->`(a, b)",
        "1 |> `else`(a)",
        "1 |> `in`(a, b)",
        "1 |> `_`(a)",
        // String heads naming ordinary symbols stay accepted (R
        // resolves a string head to a symbol before the pipe check).
        "1 |> \"names<-\"(z, 1)",
        "1 |> \"=>\"(x)",
        // Chains and precedence: `|>` binds tighter than `+`.
        "1 |> sqrt() + 1",
        "1 |> sqrt() |> log()",
        "x <- 1 |> sqrt()",
        // magrittr pipes are not restricted: bare symbols, blocks, and
        // `.[1]` extractions are all valid `%>%` right-hand sides.
        "x %>% abs",
        "x %>% { . + 1 }",
        "x %>% .[1]",
    ];
    let rejected = [
        // RHS is not a call at all.
        "1 |> sqrt",
        "1 |> 2",
        "1 |> \"a\"",
        "1 |> TRUE",
        "1 |> NA",
        "1 |> _",
        "1 |> ..1",
        "1 |> ...",
        "1 |> z + 1",
        // Bare blocks and lambdas are calls to `{` / `function` in R's
        // AST; R rejects both shapes.
        "1 |> { . + 1 }",
        "1 |> { 1 }",
        "1 |> \\(z) z",
        "1 |> function(z) z",
        // Parenthesized and namespace-qualified names are calls to
        // `(` and `::`.
        "1 |> (sqrt)",
        "1 |> (sqrt())",
        "1 |> base::sqrt",
        // Control flow on the RHS.
        "1 |> if (z) 2 else 3",
        "1 |> while (z) 2",
        "1 |> for (i in 1:2) 3",
        "1 |> repeat 2",
        // Extraction calls not rooted at the `_` placeholder.
        "1 |> z[.]",
        "1 |> z[1]",
        "1 |> z[]",
        "1 |> z[1][2]",
        "1 |> z[[1]]",
        "1 |> z[[.]][1]",
        "1 |> z$x",
        "1 |> z$.x",
        "1 |> z$.x$y",
        "1 |> z$`x y`",
        "1 |> z@x",
        "1 |> base::x[1]",
        "1 |> (z)[1]",
        "1 |> f(y)[1]",
        "1 |> f(x = _)$y",
        "1 |> `_`[1]",
        // Backquoted syntactically-special heads.
        "1 |> `+`(y)",
        "1 |> `while`(x) 1",
        "1 |> `if`(z, 1)",
        "1 |> `{`(1)",
        "1 |> `[[`(z, 1)",
        "1 |> `$`(z, 1)",
        "1 |> `@`(z, x)",
        "1 |> `(`(z)",
        "1 |> `function`(z) 1",
        "1 |> `::`(base, sqrt)",
        // `return` and `|>` itself, however spelled.
        "1 |> return(x)",
        "1 |> `return`(x)",
        "1 |> `|>`(x, y)",
        // String heads naming special operators are resolved to symbols
        // by R's parser before the pipe check, so they are rejected
        // like the backquoted spellings.
        "1 |> \"+\"(1)",
        "1 |> \"while\"(z)",
        "1 |> \"return\"(x)",
        "1 |> \"|>\"(x, y)",
        "1 |> \"if\"(z, 1)",
        "1 |> \"[[\"(z, 1)",
        // Unary and tighter-binding binary operators; R's errors name
        // the operator.
        "1 |> -x",
        "1 |> +x",
        "1 |> !x",
        "1 |> ~x",
        "1 |> ?x",
        "1 |> -f()",
        "1 |> 1:2",
        "1 |> -1:2",
        "1 |> f()^2",
        "1 |> f()**2",
        "1 |> 2^3",
        // A root identifier that merely starts with `_` (R 4.3+'s
        // placeholder lexing artifact) and non-name roots.
        "1 |> _x",
        "1 |> _x[1]",
        "1 |> _x$a",
        "1 |> _x$a[1]",
        // Assignment RHS groups the extraction under the pipe.
        "1 |> z$x <- 1",
    ];
    for source in accepted {
        let file = parse(source);
        assert!(
            file.parse_errors.is_empty() && file.syntax_violations.is_empty(),
            "{source}: accepted by R but flagged: {:?} / {:?}",
            file.parse_errors,
            file.syntax_violations
        );
    }
    for source in rejected {
        let file = parse(source);
        assert!(
            !file.syntax_violations.is_empty(),
            "{source}: rejected by R's parser but not flagged"
        );
        // Every violation must carry the exact R-verified message shape
        // and stay inside the source bounds. The trailing `1` in
        // `` 1 |> `while`(x) 1 `` is a second expression on the same
        // line, which R rejects too once it gets past the pipe.
        for violation in &file.syntax_violations {
            assert!(
                violation.message
                    == "syntax error: the pipe operator requires a function call as RHS"
                    || violation.message == "syntax error: unexpected numeric constant"
                    || (violation.message.starts_with("syntax error: function '")
                        && violation
                            .message
                            .ends_with("' not supported in RHS call of a pipe")),
                "{source}: unexpected message {:?}",
                violation.message
            );
            assert!(violation.span.start <= violation.span.end);
            assert!(violation.span.end <= source.len());
            assert!(source.is_char_boundary(violation.span.start));
            assert!(source.is_char_boundary(violation.span.end));
        }
    }
}

/// Each rejected form must carry the exact message R 4.6.1 prints for
/// the same input, not merely a correct verdict: named-operator errors
/// where R names the operator, and the generic message where R's own
/// error is generic (looser-binding binaries, and R 4.3+'s `_`-prefix
/// placeholder-lexing artifact for roots like `_x[1]`).
#[test]
fn native_pipe_rhs_messages_mirror_r_verbatim() {
    const GENERIC: &str = "syntax error: the pipe operator requires a function call as RHS";
    fn named(op: &str) -> String {
        format!("syntax error: function '{op}' not supported in RHS call of a pipe")
    }
    for (source, expected) in [
        ("1 |> z[1]", named("[")),
        ("1 |> z[[1]]", named("[[")),
        ("1 |> z$x", named("$")),
        ("1 |> z@x", named("@")),
        ("1 |> { 1 }", named("{")),
        ("1 |> \\(z) z", named("function")),
        ("1 |> (sqrt)", named("(")),
        ("1 |> base::sqrt", named("::")),
        ("1 |> base:::sqrt", named(":::")),
        ("1 |> if (z) 2 else 3", named("if")),
        // `return` and `|>`, bare, backquoted, and as string heads.
        ("1 |> return(x)", named("return")),
        ("1 |> `return`(x)", named("return")),
        ("1 |> `|>`(x, y)", named("|>")),
        ("1 |> \"+\"(1)", named("+")),
        ("1 |> \"while\"(z)", named("while")),
        ("1 |> \"return\"(x)", named("return")),
        ("1 |> \"|>\"(x, y)", named("|>")),
        // Unary operators bind tighter than `|>`; R names them.
        ("1 |> -x", named("-")),
        ("1 |> +x", named("+")),
        ("1 |> !x", named("!")),
        ("1 |> ~x", named("~")),
        ("1 |> ?x", named("?")),
        ("1 |> -f()", named("-")),
        // `^` (and `**`) and `:` bind tighter than `|>`; R names them.
        ("1 |> 1:2", named(":")),
        ("1 |> -1:2", named(":")),
        ("1 |> f()^2", named("^")),
        ("1 |> f()**2", named("^")),
        ("1 |> 2^3", named("^")),
        // R's own error is generic for these: looser-binding binaries
        // wrap the pipe, and a root merely starting with `_` trips R
        // 4.3+'s placeholder lexing (a backquoted `` `_x` `` still gets
        // the named message).
        ("1 |> z * 2", GENERIC.to_string()),
        ("1 |> z %% 2", GENERIC.to_string()),
        ("1 |> z %in% w", GENERIC.to_string()),
        ("1 |> z < 2", GENERIC.to_string()),
        ("1 |> z <- 1", GENERIC.to_string()),
        ("1 |> _x", GENERIC.to_string()),
        ("1 |> _x[1]", GENERIC.to_string()),
        ("1 |> _x$a[1]", GENERIC.to_string()),
        ("1 |> `_x`[1]", named("[")),
    ] {
        let file = parse(source);
        let [violation] = file.syntax_violations.as_slice() else {
            panic!(
                "{source}: expected exactly one violation, got {:?}",
                file.syntax_violations
            );
        };
        assert_eq!(violation.message, expected, "{source}");
    }
}

/// R's lexer skips a `#` comment byte by byte up to the newline, so a
/// stray NUL inside a comment is harmless (lava ships one in a roxygen
/// line, #698). tree-sitter's comment token stops at the NUL, which
/// used to leave a false ERROR region and lose the rest of the file.
#[test]
fn nul_byte_inside_a_comment_is_part_of_the_comment() {
    for source in [
        "f <- function() {\n  x <- 1 # comment with a NUL \0 byte\n  x + undefined_a\n}\ng <- function() undefined_b\n",
        "x <- 1 # a \0 b \0 c\ny <- 3\n",
        "a <- \"#\" # a \0 b\nz <- 2\n",
        "#' @param U \0\n#' second \0 line\nf <- function(U) U\nz <- 2\n",
    ] {
        let file = parse(source);
        assert!(
            file.parse_errors.is_empty(),
            "{source:?}: expected a clean parse, got {:?}",
            file.parse_errors
        );
        assert_eq!(file.source, source);
        assert_eq!(file.stmts.len(), 2, "{source:?}: {:?}", file.stmts);
        for comment in &file.comments {
            let line = source.lines().nth(comment.line).unwrap();
            assert_eq!(&line[comment.col + 1..], comment.body, "{source:?}");
        }
    }
}

/// Outside a comment R rejects a NUL: `unexpected end of file` in code,
/// `embedded nul in string` inside a string literal (also when that
/// string holds a `#`). Those stay parse errors.
#[test]
fn nul_byte_outside_a_comment_stays_a_parse_error() {
    for source in [
        "x <- 1 \0 + 2\ny <- 3\n",
        "x <- 1 \0\ny <- 3\n",
        "x <- \"a\0b\"\ny <- 3\n",
        "a <- \"# x \0 y\"\nz <- 2\n",
    ] {
        let file = parse(source);
        assert!(
            !file.parse_errors.is_empty(),
            "{source:?}: R rejects this NUL, expected a parse error"
        );
    }
}

/// The placeholder-discipline forms R 4.6 rejects at parse time, each
/// with R 4.6.1's message (`Rscript --vanilla -e 'parse(text = ...)'`).
#[test]
fn native_pipe_placeholder_discipline_matches_base_r() {
    let named = "syntax error: pipe placeholder can only be used as a named argument";
    let invalid = "syntax error: invalid use of pipe placeholder";
    let once = "syntax error: pipe placeholder may only appear once";
    let head = "syntax error: pipe placeholder cannot be used in the RHS function";
    for (source, message) in [
        ("1 |> f(_)", named),
        ("1 |> f(y, _)", named),
        ("1 |> f(g(_))", invalid),
        ("1 |> f(x = _ + 1)", invalid),
        ("1 |> f(y = _$a)", invalid),
        ("1 |> f(y, x = _, z = _)", once),
        ("1 |> f(x = _, _)", once),
        ("1 |> _[[1]](x)", head),
        ("1 |> _$f()", head),
        ("1 |> `+`(_, 1)", named),
        ("1 |> `[[`(a, _)", named),
        ("1 |> `$`(_, a)(1)", head),
        ("1 |> f(y = `[[`(_, 1))", invalid),
        ("_", invalid),
        ("x <- _", invalid),
        ("f(x = _)", invalid),
        ("_ |> f()", invalid),
        ("x %>% f(_)", invalid),
        ("~ _", invalid),
    ] {
        let file = parse(source);
        let messages: Vec<_> = file
            .syntax_violations
            .iter()
            .map(|v| v.message.as_str())
            .collect();
        assert_eq!(messages, [message], "{source}");
        assert!(file.syntax_violations[0].misparsed, "{source}");
    }
    // A bare `_` RHS (`x |> _`, `x |> (_)`) is reported by the pipe-shape
    // check, and the misread `_` still marks it misparsed.
    for source in ["x |> _", "x |> (_)"] {
        let file = parse(source);
        let [violation] = file.syntax_violations.as_slice() else {
            panic!("{source}: {:?}", file.syntax_violations);
        };
        assert!(violation.misparsed, "{source}");
    }
    // Accepted by R 4.6.1: one named `_` per pipe call, and `_`-rooted
    // extraction chains as the whole RHS.
    for source in [
        "x |> f(y = _)",
        "x |> base::f(y = _)",
        "x |> (f)(y = _)",
        "x |> f(1)(y = _)",
        "x |> f(y = _, ...)",
        "x |> f(y = _) |> g(z = _)",
        "x |> f(y = x |> g(z = _))",
        "x |> _$a$b",
        "x |> _[[1]]$b",
        "x |> f(`_`)",
        "`_` <- 1",
        "x$`_`",
        // R fills in `_` before its special-head check.
        "x |> `+`(e1 = _, e2 = 1)",
        "x |> `[`(x = _, 1)",
        "x |> return(x = _)",
        "x |> \"+\"(e1 = _, 1)",
        // A call spelling an extractor is R's AST for `_[...]`, `_$a`
        // (moranajp ships `` x |> `[[`(_, "en") ``).
        "x |> `[[`(_, \"en\")",
        "x |> `[`(_, 1)",
        "x |> \"$\"(_, a)",
        "x |> `[[`(x = _, 1)$a",
        "x |> `[[`(`$`(_, a), 1)",
        "x |> `[`(_, 1)[2]",
        "x |> `[[`(_, 1)$a",
    ] {
        let file = parse(source);
        assert!(
            file.syntax_violations.is_empty(),
            "{source}: {:?}",
            file.syntax_violations
        );
    }
}

/// Syntax tree-sitter accepts but R 4.6.1's `parse()` rejects (#841),
/// each with the message ry reports. Every source was checked with
/// `Rscript --vanilla -e 'parse(text = ...)'`, as were the accepted
/// neighbours below, which must stay clean.
#[test]
fn r_parse_rejections_match_base_r() {
    let deep =
        |open: &str, close: &str, n: usize| format!("x <- {}1{}", open.repeat(n), close.repeat(n));
    let overflow = "syntax error: contextstack overflow: R's parser nests at most 49 brackets and pending `if`s";
    let rejected: Vec<(String, &str, bool)> = vec![
        (
            "function(x, x) 1".into(),
            "syntax error: repeated formal argument 'x'",
            false,
        ),
        (
            "\\(x, y, x) 1".into(),
            "syntax error: repeated formal argument 'x'",
            false,
        ),
        (
            "function(x, `x`) 1".into(),
            "syntax error: repeated formal argument 'x'",
            false,
        ),
        (
            "function(..., ...) 1".into(),
            "syntax error: repeated formal argument '...'",
            false,
        ),
        (
            "fjkdsfa 2".into(),
            "syntax error: unexpected numeric constant",
            true,
        ),
        ("a b".into(), "syntax error: unexpected symbol", true),
        (
            "a \"s\"".into(),
            "syntax error: unexpected string constant",
            true,
        ),
        ("a NULL".into(), "syntax error: unexpected 'NULL'", true),
        (
            "a function() 1".into(),
            "syntax error: unexpected 'function'",
            true,
        ),
        ("{ a b }".into(), "syntax error: unexpected symbol", true),
        (
            "b <- call() {\n  d\n}".into(),
            "syntax error: unexpected '{'",
            true,
        ),
        (
            "if (TRUE) 1\nelse 2".into(),
            "syntax error: unexpected 'else'",
            true,
        ),
        (
            "f <- function() if (TRUE) 1\nelse 2".into(),
            "syntax error: unexpected 'else'",
            true,
        ),
        (
            "x <- '\\q'".into(),
            "syntax error: '\\q' is an unrecognized escape in character string",
            false,
        ),
        (
            "x <- \"\\.\"".into(),
            "syntax error: '\\.' is an unrecognized escape in character string",
            false,
        ),
        (
            "f(\"\\d\" = 1)".into(),
            "syntax error: '\\d' is an unrecognized escape in character string",
            false,
        ),
        (
            "x <- \"a\\0b\"".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "x <- \"a\\000\"".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "x <- \"a\\x00\"".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "x <- \"a\\u{0}\"".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "x <- \"a\\U00000000\"".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "x <- 1e".into(),
            "syntax error: unexpected input: exponent of `1e` has no digits",
            false,
        ),
        (
            "x <- 1E-".into(),
            "syntax error: unexpected input: exponent of `1E-` has no digits",
            false,
        ),
        (
            "x <- 1eL".into(),
            "syntax error: unexpected input: exponent of `1eL` has no digits",
            false,
        ),
        (deep("(", ")", 50), overflow, false),
        (deep("{", "}", 50), overflow, false),
        // 50 nested calls (`f(f(...))`) already exceed ry's own CST
        // depth limit, which refuses the file with an RY000 of its own.
        (format!("f({}", deep("(", ")", 49)) + ")", overflow, false),
        (deep("x[[", "]]", 25), overflow, false),
        // Counts that hover at the limit (`{ if (x)` opens and closes `(`)
        // report the overflow once, as R stops at its first.
        (
            format!("x <- {}1{}", "{ if (x) ".repeat(57), " }".repeat(57)),
            overflow,
            false,
        ),
        // A pending `if` inside brackets takes a slot of its own until an
        // `else`, `;`, `,`, newline, or closing bracket ends it, and the
        // condition's `(` sits on top of it.
        (
            format!(
                "f <- function() {{\n{}1\n{}}}",
                "if (a) {\n".repeat(25),
                "}\n".repeat(25)
            ),
            overflow,
            false,
        ),
        (format!("{{{}1}}", "if (a) ".repeat(48)), overflow, false),
        (format!("f({}1)", "if (a) ".repeat(48)), overflow, false),
        // R lexes a backticked name with the string escapes, but without
        // `\u` and `\U`; tree-sitter takes the whole name as one token.
        (
            "`a\\qb` <- 1".into(),
            "syntax error: '\\q' is an unrecognized escape in character string",
            false,
        ),
        (
            "f(`a\\q` = 1)".into(),
            "syntax error: '\\q' is an unrecognized escape in character string",
            false,
        ),
        (
            "function(`a\\q`) 1".into(),
            "syntax error: '\\q' is an unrecognized escape in character string",
            false,
        ),
        (
            "`a\\8`".into(),
            "syntax error: '\\8' is an unrecognized escape in character string",
            false,
        ),
        (
            "x$`a\\0b`".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "`a\\x00`".into(),
            "syntax error: nul character not allowed",
            false,
        ),
        (
            "`a\\xg`".into(),
            "syntax error: '\\x' used without hex digits in character string",
            false,
        ),
        (
            "`a\\u0041`".into(),
            "syntax error: \\uxxxx sequences not supported inside backticks",
            false,
        ),
        (
            "`a\\U0041`".into(),
            "syntax error: \\Uxxxxxxxx sequences not supported inside backticks",
            false,
        ),
        // An octal escape holds one byte.
        (
            "x <- \"\\400\"".into(),
            "syntax error: \\400 exceeds maximum allowed octal value \\377",
            false,
        ),
        (
            "x <- '\\777'".into(),
            "syntax error: \\777 exceeds maximum allowed octal value \\377",
            false,
        ),
        (
            "`\\400`".into(),
            "syntax error: \\400 exceeds maximum allowed octal value \\377",
            false,
        ),
    ];
    for (source, message, misparsed) in &rejected {
        let file = parse(source);
        assert!(
            file.parse_errors.is_empty(),
            "{source}: {:?}",
            file.parse_errors
        );
        let found: Vec<_> = file
            .syntax_violations
            .iter()
            .map(|v| (v.message.as_str(), v.misparsed))
            .collect();
        assert_eq!(found, [(*message, *misparsed)], "{source}");
    }
    let accepted: Vec<String> = vec![
        "function(x, y) 1".into(),
        "f <- function(a) function(a) a".into(),
        "function(x, ..., y) 1".into(),
        "a; b".into(),
        "a\nb".into(),
        "a # c\nb".into(),
        "{ a; b }".into(),
        "a ~b".into(),
        "{ if (TRUE) 1\nelse 2 }".into(),
        "(if (TRUE) 1\nelse 2)".into(),
        "f(if (TRUE) 1\nelse 2)".into(),
        "x <- `else`".into(),
        "x <- \"\\n\\r\\t\\b\\a\\f\\v\\\\\\'\\\"\\`\\ \"".into(),
        "x <- \"a\\\nb\"".into(),
        "x <- c(\"\\1\\12\\101\\x41\", \"\\u00e9\\u{e9}\\U0001F600\")".into(),
        "x <- r\"(\\q \\0)\"".into(),
        "x <- c(1.e5, .5e3, 1e+5, 1E-5, 1e5L, 1e3i, 0x1p3, 0x1.8, 0X1P-3, 1., 1.L)".into(),
        deep("(", ")", 49),
        deep("x[[", "]]", 24),
        format!("{}1{}", "(1) + ".repeat(60), ""),
        "`a\\nb`".into(),
        "`a\\101\\x41\\`\\ \\\\`".into(),
        "`a\\\nb`".into(),
        "`\\x7f\\177`".into(),
        "x <- \"\\377\\0377\"".into(),
        // Each `else`, `;`, `,`, or newline ends a pending `if`.
        format!(
            "f <- function() {{\n{}1\n{}}}",
            "if (a) {\n".repeat(24),
            "}\n".repeat(24)
        ),
        format!("{{{}1}}", "if (a) ".repeat(47)),
        format!("f({}1)", "if (a) ".repeat(47)),
        format!("{{ {}1 }}", "if (a) 1 else ".repeat(80)),
        format!("{{ {}}}", "if (a) 1; ".repeat(80)),
        format!("{{\n{}}}", "if (a) 1\n".repeat(80)),
        format!("{{\n{}}}", "if (a) 1 # ; c\n".repeat(80)),
        // `parse(file = ...)` reads a lone CR as a line end.
        format!("{{{}}}", "if (a) 1\r".repeat(48)),
        format!("f({}1)", "if (a) 1, ".repeat(80)),
        format!("{{{}}}", "if (a) {{ if (b) 1 }}\n".repeat(80)),
    ];
    for source in &accepted {
        let file = parse(source);
        assert!(
            file.parse_errors.is_empty() && file.syntax_violations.is_empty(),
            "{source}: accepted by R but flagged: {:?} / {:?}",
            file.parse_errors,
            file.syntax_violations
        );
    }
}

/// R's parser nests at most 49 brackets ("contextstack overflow" at 50;
/// `[[` takes two slots, and an `if` inside braces one more). Every form
/// below is the deepest R 4.6.1 accepts (`Rscript --vanilla -e
/// 'parse(text = ...)'`; one level more fails), and ry must parse it rather
/// than report its own nesting limit (#887).
#[test]
fn deepest_bracket_nesting_r_accepts_parses() {
    let nest = |open: &str, inner: &str, close: &str, n: usize| {
        format!("{}{inner}{}", open.repeat(n), close.repeat(n))
    };
    for source in [
        format!("x{}", nest("[x", "", "]", 49)),
        format!("x{}", nest("[[x", "", "]]", 24)),
        nest("f(", "1", ")", 49),
        nest("f(a = ", "1", ")", 49),
        nest("x$f(", "1", ")", 49),
        nest("pkg::f(", "1", ")", 49),
        format!("x <- {}", nest("list(a = ", "1", ")", 49)),
        format!("x <- {}", nest("(", "1", ")", 49)),
        format!("x <- {}", nest("{", "1", "}", 49)),
        nest("for (i in x) { ", "1", " }", 49),
        nest("if (a) { ", "1", " }", 25),
        nest("tryCatch({ ", "1", " }, error = identity)", 24),
    ] {
        let file = parse(&source);
        assert!(file.parse_errors.is_empty(), "{source}");
        assert!(!file.stmts.is_empty(), "{source}");
    }
}

#[test]
fn dollar_and_argument_tags_decode_escapes_and_raw_strings() {
    let call_file = parse(r#"f("a\nb" = 1, r"(a\nb)" = 2, `c\x64` = 3)"#);
    assert!(call_file.parse_errors.is_empty());
    let [Stmt::Expr(Expr::Call { args, .. })] = call_file.stmts.as_slice() else {
        panic!("expected single call: {:?}", call_file.stmts);
    };
    assert_eq!(args[0].name.as_deref(), Some("a\nb"));
    assert_eq!(args[1].name.as_deref(), Some(r"a\nb"));
    assert_eq!(args[2].name.as_deref(), Some("cd"));

    for (src, expected_name, expected_raw) in [
        (r#"d$"a\nb""#, "a\nb", r#""a\nb""#),
        (r#"d$r"(a\nb)""#, r"a\nb", r#"r"(a\nb)""#),
        (r"d$`a\nb`", "a\nb", r"`a\nb`"),
        (r"d$`a\\u`", r"a\u", r"`a\\u`"),
    ] {
        let file = parse(src);
        assert!(file.parse_errors.is_empty(), "{src}");
        let [Stmt::Expr(Expr::Index { args, .. })] = file.stmts.as_slice() else {
            panic!("expected index expr for {src}: {:?}", file.stmts);
        };
        assert_eq!(args[0].name.as_deref(), Some(expected_name), "{src}");
        assert_eq!(&src[args[0].span.start..args[0].span.end], expected_raw);
    }
}

#[test]
fn hexadecimal_double_literals_lower_to_double() {
    for (src, expected) in [
        ("0x10", 16.0),
        ("0xFF", 255.0),
        ("0x1p3", 8.0),
        ("0x1.fp+2", 7.75),
        ("0X1P-3", 0.125),
        ("0x1.8", 1.5),
        ("0x.1", 0.0625),
    ] {
        let file = parse(src);
        assert!(
            matches!(&file.stmts[..], [Stmt::Expr(Expr::Double(v, _))] if *v == expected),
            "{src}: expected Double({expected}), got {:?}",
            file.stmts
        );
    }
}

#[test]
fn malformed_while_and_repeat_do_not_recurse() {
    for src in ["while (TRUE)", "while ()", "repeat", "while (TRUE) {"] {
        let file = parse(src);
        assert!(!file.parse_errors.is_empty(), "{src}");
    }
}
