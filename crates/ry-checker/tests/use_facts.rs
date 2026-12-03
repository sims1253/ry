use ry_checker::{CalleeOrigin, Checker, UseFact};
use ry_core::{Mode, RParser};

#[test]
fn use_capture_is_optional_and_preserves_diagnostics() {
    let mut parser = RParser::new().unwrap();
    let file = parser.parse("test.R", "x <- 1L\ny <- x + \"a\"\n").unwrap();
    let mut plain = Checker::new("test.R");
    let expected = plain.check(&file).to_vec();
    assert!(!expected.is_empty());
    assert!(plain.take_use_facts().reads.is_empty());

    let mut captured = Checker::new("test.R");
    captured.enable_use_capture();
    assert_eq!(captured.check(&file), expected);
    let facts = captured.take_use_facts();
    assert_eq!(facts.reads.len(), 1);
    let (span, ty) = &facts.reads[0];
    assert_eq!(&file.source[span.start..span.end], "x");
    assert_eq!(ty.mode, Mode::Integer);
    assert!(captured.take_use_facts().reads.is_empty());
}

#[test]
fn a_read_has_the_type_flowing_to_that_use() {
    let mut parser = RParser::new().unwrap();
    let source = "x <- 1L\na <- x\nx <- \"s\"\nb <- x\n";
    let file = parser.parse("test.R", source).unwrap();
    let mut checker = Checker::new("test.R");
    checker.enable_use_capture();
    checker.check(&file);
    let facts = checker.take_use_facts();
    let mode_at = |needle: usize| match facts.at(needle) {
        Some(UseFact::Read(_, ty)) => ty.mode,
        other => panic!("no read at {needle}: {other:?}"),
    };
    assert_eq!(mode_at(source.find("a <- x").unwrap() + 5), Mode::Integer);
    assert_eq!(mode_at(source.find("b <- x").unwrap() + 5), Mode::Character);
    assert!(facts.at(0).is_none(), "an assignment target is not a read");
}

#[test]
fn a_call_head_records_its_callee_and_result() {
    let mut parser = RParser::new().unwrap();
    let source = "helper <- function(a) paste(a)\nv <- helper(1L)\nm <- nchar(\"a\")\nq <- nosuch(1)\nf <- function(g) g(1)\n";
    let file = parser.parse("test.R", source).unwrap();
    let mut checker = Checker::new("test.R");
    checker.enable_use_capture();
    checker.check(&file);
    let facts = checker.take_use_facts();
    let call_at = |needle: &str| match facts.at(source.find(needle).unwrap()) {
        Some(UseFact::Call(_, call)) => call.clone(),
        other => panic!("no call at {needle}: {other:?}"),
    };

    let helper = call_at("helper(1L)");
    assert_eq!(helper.name, "helper");
    assert!(
        matches!(&helper.callee, CalleeOrigin::Project { path, .. } if path == "test.R"),
        "{helper:?}"
    );
    assert_eq!(helper.params.as_deref(), Some(&["a".to_owned()][..]));

    let nchar = call_at("nchar(");
    assert!(
        matches!(&nchar.callee, CalleeOrigin::Package { package: None, .. }),
        "{nchar:?}"
    );
    assert_eq!(
        nchar
            .params
            .as_deref()
            .and_then(<[String]>::first)
            .map(String::as_str),
        Some("x")
    );
    assert_eq!(nchar.result.mode, Mode::Integer);

    assert_eq!(call_at("nosuch(1)").callee, CalleeOrigin::Unknown);
    assert_eq!(call_at("g(1)").callee, CalleeOrigin::Local);
}

fn call_facts(source: &str, configure: impl FnOnce(&mut Checker)) -> ry_checker::UseFacts {
    let mut parser = RParser::new().unwrap();
    let file = parser.parse("test.R", source).unwrap();
    let mut checker = Checker::new("test.R");
    configure(&mut checker);
    checker.enable_use_capture();
    checker.check(&file);
    checker.take_use_facts()
}

fn call_at(facts: &ry_checker::UseFacts, source: &str, needle: &str) -> ry_checker::CallFact {
    match facts.at(source.find(needle).unwrap()) {
        Some(UseFact::Call(_, call)) => call.clone(),
        other => panic!("no call at {needle}: {other:?}"),
    }
}

#[test]
fn a_formal_does_not_hide_the_project_function_the_checker_selects() {
    // The checker selects the project `f` for `f(1)`: a formal that may be
    // a function does not shadow the table. Hover must agree.
    let source = "f <- function(x) 1L\ng <- function(f) f(1)\n";
    let facts = call_facts(source, |_| {});
    let call = call_at(&facts, source, "f(1)");
    assert!(
        matches!(&call.callee, CalleeOrigin::Project { definition, .. } if definition.start == 5),
        "{call:?}"
    );
    assert_eq!(call.params.as_deref(), Some(&["x".to_owned()][..]));
}

#[test]
fn a_nested_literal_shows_its_formals() {
    let source = "outer <- function() {\n  helper <- function(a, b) 1L\n  helper(1, 2)\n}\n";
    let facts = call_facts(source, |_| {});
    let call = call_at(&facts, source, "helper(1, 2)");
    assert!(
        matches!(&call.callee, CalleeOrigin::Project { .. }),
        "{call:?}"
    );
    assert_eq!(
        call.params.as_deref(),
        Some(&["a".to_owned(), "b".to_owned()][..])
    );
}

#[test]
fn spaced_and_quoted_heads_are_recorded() {
    let source = "w <- stats :: sd(c(1, 2))\nk <- `nchar`(\"a\")\n";
    let facts = call_facts(source, |_| {});
    let sd = call_at(&facts, source, "stats ::");
    assert!(
        matches!(&sd.callee, CalleeOrigin::Package { package: Some(package), .. } if package == "stats"),
        "{sd:?}"
    );
    // The checker does not resolve a backticked head yet; hover still
    // reports what it saw there.
    let nchar = call_at(&facts, source, "`nchar`");
    assert_eq!(nchar.name, "`nchar`");
}

#[test]
fn statement_returns_are_recorded() {
    let source = "h <- function(x) {\n  if (x) {\n    return(1L)\n  }\n  invisible(\"s\")\n}\n";
    let facts = call_facts(source, |_| {});
    let invisible = call_at(&facts, source, "invisible(");
    assert_eq!(invisible.name, "invisible");
    assert_eq!(invisible.result.mode, Mode::Character);
    assert_eq!(call_at(&facts, source, "return(").name, "return");
}

#[test]
fn an_import_from_a_base_package_names_that_package() {
    let source = "w <- sd(c(1, 2))\n";
    let facts = call_facts(source, |checker| {
        checker.set_imported_from([("sd".to_owned(), "stats".to_owned())].into());
    });
    let call = call_at(&facts, source, "sd(");
    assert!(
        matches!(&call.callee, CalleeOrigin::Package { package: Some(package), .. } if package == "stats"),
        "{call:?}"
    );
}

#[test]
fn a_masked_statement_exit_head_records_no_callee() {
    // A user function may mask base's `invisible` here, or may be installed
    // only after the call runs, so ry claims neither callee (#996).
    let source = "invisible <- function(x) \"s\"\nh <- function() {\n  invisible(1L)\n}\n";
    let facts = call_facts(source, |_| {});
    let at = source.find("invisible(1L)").unwrap();
    assert!(
        !matches!(facts.at(at), Some(UseFact::Call(..))),
        "{:?}",
        facts.at(at)
    );
}

#[test]
fn a_masked_statement_exit_head_claims_no_value() {
    // R may call base's `invisible` or the user function here (#996), so the
    // statement adds an unknown value to the function's result, also when it
    // ends an `if` arm whose sibling is typed.
    let source = "invisible <- function(x) \"s\"\n\
                  h <- function() {\n  invisible(1L)\n}\n\
                  k <- function() {\n  if (TRUE) invisible(1L) else 2L\n}\n\
                  x <- h()\ny <- k()\n";
    let file = RParser::new().unwrap().parse("test.R", source).unwrap();
    let (_, scope) = Checker::new("test.R").check_with_scope(&file);
    for name in ["x", "y"] {
        let value = scope.get(name).unwrap();
        assert!(value.mode.is_unknown(), "{name}: {value:?}");
    }
}

#[test]
fn an_opaque_call_carries_its_attributed_reason() {
    use ry_checker::OpacityReason;
    // The import reason is covered by #809's project tests.
    let source = "a <- mystery(1)\nf <- function(x) print(x)\nn <- nchar(\"s\")\n";
    let facts = call_facts(source, |_| {});
    let mystery = call_at(&facts, source, "mystery(");
    assert_eq!(mystery.opacity, Some(OpacityReason::NoStub), "{mystery:?}");
    assert_eq!(mystery.params, None, "an unknown callee has no formals");
    let print = call_at(&facts, source, "print(");
    assert_eq!(
        print.opacity,
        Some(OpacityReason::S3UnknownClass),
        "{print:?}"
    );
    let nchar = call_at(&facts, source, "nchar(");
    assert_eq!(nchar.opacity, None, "a known result has no reason");
}

#[test]
fn a_reason_from_one_visit_does_not_outlive_a_disagreeing_visit() {
    // The first visit of `fn()` finds no binding (no stub); the revisit
    // after the assignment resolves the local function, still opaquely.
    let source = "y <- identical({ fn(); fn <- function() .Call(native); list(1L) }[1L], 1L)\n";
    let facts = call_facts(source, |_| {});
    let call = call_at(&facts, source, "fn()");
    assert!(call.result.mode.is_unknown(), "{call:?}");
    assert_eq!(call.opacity, None, "{call:?}");
}
