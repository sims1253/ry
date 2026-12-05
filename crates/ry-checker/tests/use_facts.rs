use ry_checker::{CalleeOrigin, Checker, TypeOrigin, UseFact};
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
    let (span, read) = &facts.reads[0];
    assert_eq!(&file.source[span.start..span.end], "x");
    assert_eq!(read.ty.mode, Mode::Integer);
    assert_eq!(read.origin, TypeOrigin::Inferred);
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
        Some(UseFact::Read(_, read)) => read.ty.mode,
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

#[test]
fn a_dispatching_call_names_the_project_method_it_selects() {
    use ry_checker::S3Dispatch;
    let source = "print.foo <- function(x, ...) \"printed\"\n\
                  obj <- structure(list(), class = \"foo\")\n\
                  a <- print(obj)\n\
                  area <- function(s) UseMethod(\"area\")\n\
                  area.square <- function(s) 1\n\
                  area.circle <- function(s) 2\n\
                  sq <- structure(list(), class = \"square\")\n\
                  v <- area(sq)\n";
    let facts = call_facts(source, |_| {});
    for (needle, method, definition) in [
        ("print(obj)", "print.foo", 13),
        (
            "area(sq)",
            "area.square",
            source.find("function(s) 1").unwrap(),
        ),
    ] {
        let call = call_at(&facts, source, needle);
        match &call.dispatch {
            Some(S3Dispatch::Method(selected)) => {
                assert_eq!(selected.name, method, "{call:?}");
                let (path, span) = selected.definition.as_ref().expect("a literal method");
                assert_eq!((path.as_str(), span.start), ("test.R", definition));
            }
            other => panic!("{needle}: {other:?}"),
        }
    }
}

#[test]
fn an_unknown_receiver_class_lists_the_candidate_methods() {
    use ry_checker::S3Dispatch;
    let source = "print.foo <- function(x, ...) \"printed\"\n\
                  f <- function(y) print(y)\n\
                  area <- function(s) UseMethod(\"area\")\n\
                  area.square <- function(s) 1\n\
                  area.circle <- function(s) 2\n\
                  g <- function(z) area(z)\n\
                  n <- nchar(\"s\")\n";
    let facts = call_facts(source, |_| {});
    let names = |needle: &str| match call_at(&facts, source, needle).dispatch {
        Some(S3Dispatch::Candidates(candidates)) => candidates
            .into_iter()
            .map(|candidate| candidate.name)
            .collect::<Vec<_>>(),
        other => panic!("{needle}: {other:?}"),
    };
    assert_eq!(names("print(y)"), ["print.foo"]);
    assert_eq!(names("area(z)"), ["area.circle", "area.square"]);
    assert_eq!(call_at(&facts, source, "nchar(").dispatch, None);
}

#[test]
fn dispatch_claims_only_what_the_receiver_proves() {
    use ry_checker::S3Dispatch;
    let source = "area <- function(s) UseMethod(\"area\")\n\
                  area.foo <- function(s) 1\n\
                  area.bar <- function(s) 2\n\
                  area.default <- function(s) 0\n\
                  k <- function(x) if (inherits(x, \"foo\")) area(x)\n\
                  h <- area(1L)\n\
                  d <- area(structure(list(), class = \"zzz\"))\n";
    let facts = call_facts(source, |_| {});
    // `inherits()` proves `foo` is among the classes, not that it comes
    // first: an earlier `bar` would select `area.bar`.
    let guarded = call_at(&facts, source, "area(x)");
    assert!(
        !matches!(guarded.dispatch, Some(S3Dispatch::Method(_))),
        "{guarded:?}"
    );
    // A classless receiver has a known (empty) class.
    let classless = call_at(&facts, source, "area(1L)");
    assert!(
        !matches!(classless.dispatch, Some(S3Dispatch::Candidates(_))),
        "{classless:?}"
    );
    match call_at(&facts, source, "area(structure").dispatch {
        Some(S3Dispatch::Method(method)) => assert_eq!(method.name, "area.default"),
        other => panic!("{other:?}"),
    }
    // A full four-slot class vector may be truncated: a class past the
    // stored ones could select another method, so `default` gets no claim.
    let full = "area <- function(s) UseMethod(\"area\")\n\
                area.default <- function(s) 0\n\
                f <- area(structure(list(), class = c(\"a\", \"b\", \"c\", \"d\")))\n";
    let facts = call_facts(full, |_| {});
    let full = call_at(&facts, full, "area(structure");
    assert!(
        !matches!(full.dispatch, Some(S3Dispatch::Method(_))),
        "{full:?}"
    );
}

#[test]
fn dispatch_claims_nothing_r_would_not_run() {
    use ry_checker::S3Dispatch;
    let source = "sum.default <- function(x, ...) 0\n\
                  s <- sum(structure(list(a = 1), class = \"weird\"))\n\
                  print.tbl <- function(x, ...) \"t\"\n\
                  p <- print(structure(data.frame(a = 1), class = c(\"data.frame\", \"tbl\")))\n";
    let facts = call_facts(source, |_| {});
    // A Math/Summary member has no `default` fallback: a miss runs the
    // internal primitive.
    let sum = call_at(&facts, source, "sum(");
    assert!(
        !matches!(sum.dispatch, Some(S3Dispatch::Method(_))),
        "{sum:?}"
    );
    // Base's `print.data.frame` answers the earlier class.
    let print = call_at(&facts, source, "print(structure");
    assert!(
        !matches!(print.dispatch, Some(S3Dispatch::Method(_))),
        "{print:?}"
    );
    // R tries the group rung at each class before the next class:
    // `Math.a` answers `abs` on `c("a", "b")` before `abs.b`.
    let group = "Math.a <- function(x, ...) 1\n\
                 abs.b <- function(x) 2\n\
                 m <- abs(structure(1, class = c(\"a\", \"b\")))\n";
    let facts = call_facts(group, |_| {});
    let abs = call_at(&facts, group, "abs(structure");
    assert!(
        !matches!(&abs.dispatch, Some(S3Dispatch::Method(method)) if method.name == "abs.b"),
        "{abs:?}"
    );
}

#[test]
fn a_runtime_registration_withholds_the_dispatch_claim() {
    use ry_checker::S3Dispatch;
    // `.onLoad` registers `areaForA` for class "a" at run time. ry does not
    // track the registered pair, so it cannot rule out that it answers an
    // earlier class than `area.b`: R runs `areaForA` here.
    let source = "area <- function(s) UseMethod(\"area\")\n\
                  area.b <- function(s) 2\n\
                  areaForA <- function(s) 1\n\
                  .onLoad <- function(libname, pkgname) registerS3method(\"area\", \"a\", areaForA)\n\
                  f <- area(structure(list(), class = c(\"a\", \"b\")))\n\
                  g <- function(z) area(z)\n";
    let facts = call_facts(source, |_| {});
    let known = call_at(&facts, source, "area(structure");
    assert!(
        !matches!(known.dispatch, Some(S3Dispatch::Method(_))),
        "{known:?}"
    );
    // The unknown-class inventory stays: it claims no dispatch.
    assert!(
        matches!(
            call_at(&facts, source, "area(z)").dispatch,
            Some(S3Dispatch::Candidates(_))
        ),
        "{facts:?}"
    );
}

#[test]
fn a_registered_generic_still_lists_candidates() {
    use ry_checker::S3Dispatch;
    // A package registers its methods in NAMESPACE. For a base generic
    // that registration answers dispatch before the unknown-class path.
    let source = "print.foo <- function(x, ...) \"printed\"\n\
                  g <- function(z) print(z)\n";
    let facts = call_facts(source, |checker| {
        checker.set_external_s3_methods([("print".to_owned(), "foo".to_owned())].into());
    });
    match call_at(&facts, source, "print(z)").dispatch {
        Some(S3Dispatch::Candidates(candidates)) => {
            let names: Vec<_> = candidates.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(names, ["print.foo"]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn r6_new_call_records_generator_read_use_fact() {
    let source = "\
Gen <- R6::R6Class(\"Gen\", public = list(run = function() 1))
x <- Gen$new()
";
    let facts = call_facts(source, |_| {});
    let offset = source.find("Gen$new()").unwrap();
    assert!(
        matches!(facts.at(offset), Some(UseFact::Read(..))),
        "expected Gen in Gen$new() to record a read use-fact: {facts:?}"
    );
}

#[test]
fn read_and_call_facts_record_declared_vs_inferred_provenance() {
    use ry_core::declarations::{
        AssignmentSemantics, AtomicMode, DeclarationRecord, DeclarationSource, DeclarationTarget,
        DeclaredParameter, DeclaredSignature, EvaluationSemantics, EvidenceUse, ParameterForm,
        SupplyStatus, Translation, TypeExpr,
    };

    let source = "\
early <- f(1L, FALSE)
f <- function(x, cond) {
  a <- x
  for (i in integer()) {}
  e <- x
  if (length(x) <= 1L) stop(\"short\")
  g <- x
  if (cond) {
    x <- 1L
    b <- x
  }
  c <- x
  x <- \"s\"
  d <- x
}
bad_formal <- function(y) y
r <- f(1L, TRUE)
rb <- bad_formal(1L)
v <- letters
m <- nchar(\"ab\")
t1 <- ifelse(c(TRUE, FALSE), 1L, 2L)
t2 <- ifelse(logical(0), 1L, 2L)
s1 <- shiny::testServer(function() NULL, {})
helper <- function(z) paste(z)
h <- helper(1L)
";
    let mut parser = RParser::new().unwrap();
    let file = parser.parse("R/main.R", source).unwrap();
    let def_span = |stmt: &ry_core::ast::Stmt| match stmt {
        ry_core::ast::Stmt::Assign {
            value: ry_core::ast::Expr::Function { span, .. },
            ..
        } => *span,
        other => panic!("expected function assignment, got {other:?}"),
    };
    let definition = def_span(&file.stmts[1]);
    let bad_definition = def_span(&file.stmts[2]);
    let make_record = |def: ry_core::Span, display: &str| DeclarationRecord {
        source: DeclarationSource {
            provider: "test".into(),
            provider_version: None,
            path: "R/main.R".into(),
            target: DeclarationTarget {
                path: "R/main.R".into(),
                definition: def,
                display_name: Some(display.into()),
            },
            span: def,
            raw: String::new(),
        },
        evidence: EvidenceUse::AdoptedContract,
        assumptions: Vec::new(),
        translation: Translation::Exact(DeclaredSignature {
            parameters: vec![DeclaredParameter {
                name: "x".into(),
                form: ParameterForm::Ordinary,
                supplied: SupplyStatus::Required,
                evaluation: EvaluationSemantics::Promise,
                constraint: Some(TypeExpr::atomic(AtomicMode::Integer)),
            }],
            return_constraint: None,
            assignment: AssignmentSemantics::EntryOnly,
        }),
    };
    let mut checker = Checker::new("R/main.R");
    checker.set_declaration_records(vec![
        make_record(definition, "f"),
        make_record(bad_definition, "bad_formal"),
    ]);
    checker.enable_use_capture();
    checker.check(&file);
    let facts = checker.take_use_facts();

    let read_origin = |needle: &str, ident_offset: usize| {
        let pos = source.find(needle).unwrap() + ident_offset;
        match facts.at(pos) {
            Some(UseFact::Read(_, read)) => read.origin,
            other => panic!("no read at {needle}: {other:?}"),
        }
    };
    assert_eq!(read_origin("a <- x", 5), TypeOrigin::Contract);
    assert_eq!(read_origin("e <- x", 5), TypeOrigin::Contract);
    assert_eq!(read_origin("g <- x", 5), TypeOrigin::Mixed);
    assert_eq!(read_origin("b <- x", 5), TypeOrigin::Inferred);
    assert_eq!(read_origin("c <- x", 5), TypeOrigin::Mixed);
    assert_eq!(read_origin("d <- x", 5), TypeOrigin::Inferred);
    assert_eq!(read_origin("v <- letters", 5), TypeOrigin::Stub);

    assert_eq!(
        call_at(&facts, source, "nchar(").result_origin,
        TypeOrigin::Stub
    );
    assert_eq!(
        call_at(&facts, source, "ifelse(c(").result_origin,
        TypeOrigin::Stub
    );
    assert_eq!(
        call_at(&facts, source, "ifelse(logical(0)").result_origin,
        TypeOrigin::Mixed
    );
    assert_eq!(
        call_at(&facts, source, "shiny::testServer(").result_origin,
        TypeOrigin::Stub
    );
    assert_eq!(
        call_at(&facts, source, "helper(1L)").result_origin,
        TypeOrigin::Inferred
    );
    let early_call = call_at(&facts, source, "f(1L, FALSE)");
    assert!(
        early_call.declared_contract.is_none(),
        "call before definition must not claim adopted contract: {early_call:?}"
    );
    let bad_call = call_at(&facts, source, "bad_formal(1L)");
    assert!(
        bad_call.declared_contract.is_none(),
        "rejected formal-mismatch contract must not appear on call fact: {bad_call:?}"
    );
    let f_call = call_at(&facts, source, "f(1L, TRUE)");
    assert!(
        f_call.declared_contract.is_some(),
        "expected adopted contract on call fact: {f_call:?}"
    );
}
