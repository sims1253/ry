//! Call contracts of one-operation project bodies (#646).

use super::*;

fn contract_errors(source: &str) -> Vec<String> {
    check(source)
        .into_iter()
        .filter(|diagnostic| diagnostic.code == "RY092")
        .map(|diagnostic| diagnostic.message)
        .collect()
}

#[test]
fn a_one_operation_body_demands_its_formal_at_call_sites() {
    for (source, operator) in [
        ("f <- function(x) x + 1L; f('oops')", "an operand of `+`"),
        ("f <- function(x) 2 * x; f(list(1))", "an operand of `*`"),
        (
            "f <- function(x) x %/% 2L; f(identity)",
            "an operand of `%/%`",
        ),
        ("f <- function(x) x ^ TRUE; f(x = 'a')", "an operand of `^`"),
        (
            "f <- function(df) df$value * 2; f(1:3)",
            "the receiver of `$`",
        ),
        ("f <- function(df) df$value; f('a')", "the receiver of `$`"),
        (
            "f <- function(x) x + 1L; g <- function() f('oops')",
            "an operand of `+`",
        ),
        (
            "g <- function() f('a'); f <- function(x) x + 1L; g()",
            "an operand of `+`",
        ),
        // Frame readers and fresh environments install nothing elsewhere.
        (
            "p <- function(x) UseMethod('p'); q <- function() get('p', envir = environment()); r <- local({ n <- 1L; n }); f <- function(x) x + 1L; f('oops')",
            "an operand of `+`",
        ),
        // Widened contracts (#989): braced, parenthesized, return(), straight-line, and nested.
        ("f <- function(x) { x + 1L }; f('a')", "an operand of `+`"),
        ("f <- function(x) (x + 1L); f('a')", "an operand of `+`"),
        ("f <- function(x) x + (1L); f('a')", "an operand of `+`"),
        (
            "f <- function(x) return(x + 1L); f('a')",
            "an operand of `+`",
        ),
        (
            "f <- function(x) { return(x + 1L) }; f('a')",
            "an operand of `+`",
        ),
        (
            "g <- function(x) {\n  y <- x * 2\n  y + 1\n}\ng('a')",
            "an operand of `*`",
        ),
        (
            "g <- function(x) {\n  scale <- 2\n  x * scale\n}\ng('a')",
            "an operand of `*`",
        ),
        (
            "g <- function(x) {\n  y <- x\n  y + 1L\n}\ng('a')",
            "an operand of `+`",
        ),
        (
            "g <- function(x) {\n  x <- x * 2\n  x\n}\ng('a')",
            "an operand of `*`",
        ),
        (
            "outer <- function() {\n  h <- function(df) df$value\n  h(1:3)\n}",
            "the receiver of `$`",
        ),
        (
            "outer <- function() {\n  h <- function(x) {\n    y <- x * 2\n    y + 1\n  }\n  h('a')\n}",
            "an operand of `*`",
        ),
    ] {
        let errors = contract_errors(source);
        assert!(
            errors.len() == 1 && errors[0].contains(operator),
            "{source}: {errors:?}"
        );
    }
}

#[test]
fn only_a_proven_base_operation_on_a_supplied_unclassed_actual_is_a_demand() {
    for source in [
        // Values the operation accepts, or dispatches on.
        "f <- function(x) x + 1L; f(2L); f(TRUE); f(NULL)",
        "f <- function(x) x + 1L; f(structure('a', class = 'myop'))",
        "f <- function(df) df$value * 2; f(list(value = 1)); f(NULL)",
        "f <- function(x = 'a') x + 1L; f()",
        "f <- function(x) x + 1L; g <- function(...) f(...); g('a')",
        // S1: an unforced actual's effect never reaches the bound one.
        "f <- function(x, ...) x + 1L; v <- 1L; f({v <- 'a'}, x = v)",
        "id <- function(x, ...) x; v <- 1L; id({v <- 'a'}, x = v) + 1L",
        // Bodies whose demands are not straight-line or rely on non-literal co-operands.
        "f <- function(x) -x + 1L; f('a')",
        "f <- function(x) x + offset; f('a')",
        "f <- function(x, y) x + y; f('a', 1L)",
        "f <- function(x) x$a$b; f(1L)",
        "f <- function(x) x == 1L; f('a')",
        // Straight-line rebinding, control flow, or calls before the demand stay silent (#989).
        "f <- function(x) { x <- 1L; x + 1L }; f('a')",
        "f <- function(x) { y <- x; y <- 1L; y + 1L }; f('a')",
        "f <- function(x) { if (is.character(x)) return(0L); x + 1L }; f('a')",
        "f <- function(x) { stop('boom'); x + 1L }; f('a')",
        // Masked base syntax (`{`, `(`, `return`, `<-`, `=`) disables widened contracts (#989).
        "`{` <- function(...) 1L; f <- function(x) { x + 1L }; f('a')",
        "`(` <- function(x) 1L; f <- function(x) (x + 1L); f('a')",
        "`(` <- function(x) 1L; f <- function(x) x + (1L); f('a')",
        "return <- function(x) 1L; f <- function(x) return(x + 1L); f('a')",
        "`<-` <- function(a, b) 1L; f <- function(x) { y <- x * 2; y + 1 }; f('a')",
        "`=` <- function(a, b) 1L; f <- function(x) { y = x * 2; y + 1 }; f('a')",
        "`(` <- function(x) 10L; f <- function(x) return((x + 1L)); f('a')",
        "`(` <- function(x) 10L; f <- function(x) { y <- (x + 1L); y }; f('a')",
        "`:=` <- function(a, b) 10L; f <- function(x) y := x + 1L; f('a')",
        "f <- function(x) y := x + 1L; f('a')",
        "f <- function(x, `{`) { x + 1L }; f('a', function(...) 1L)",
        "f <- function(x, return) return(x + 1L); f('a', function(v) 1L)",
        // Nested definitions with masked syntax or intervening unknown calls stay silent (#989).
        "outer <- function() { `{` <- function(...) 1L; h <- function(x) { x + 1L }; h('a') }",
        "outer <- function() { return <- function(x) 1L; h <- function(x) return(x + 1L); h('a') }",
        "outer <- function() { h <- function(df) df$value; unknown_fn(); h(1:3) }",
        "outer <- function(y = { h <- paste; NULL }) { h <- function(df) df$value; y; h(1:3) }",
        "outer <- function() { h <- function(df) df$value; g <- function() h(1:3); h <- paste; g() }",
        // S9: a default may replace the formal.
        "f <- function(x, y = {x <- 1L; NULL}) x + 1L; f('a')",
        // The operator is not base where the function is defined.
        "f <- function(x, `+`) x + 1L; f('a', paste)",
        "f <- function(x) x + 1L; `+` <- function(e1, e2) paste(e1, e2); f('a')",
        "f <- function(df) df$value; `$` <- function(x, name) 1; f('a')",
        // The call may reach a different literal.
        "f <- function(x) x + 1L; g <- function() f('a'); f <- function(x) paste(x)",
        "f <- function(x) x + 1L; f <- function(x, y) paste(x); g <- function() f('a')",
        // An eager call before the definition reaches base, and a quoted
        // local spelling binds the same name.
        "y <- sort('b'); sort <- function(x) x + 1L",
        "invoke <- function() paste('a'); invoke(); paste <- function(x) x + 1L",
        "paste <- function(x) x + 1L; invoke <- function(`paste`) paste('a'); invoke(base::paste)",
        "paste <- function(x) x + 1L; invoke <- function(`pa\\x73te`) paste('a'); invoke(base::paste)",
        // An enclosing frame may bind the name: a forced default (S6), a
        // later write (S7), or an installer.
        "f <- function(x) x + 1L; h <- function(y = { f <- paste; NULL }) { y; f('a') }",
        "f <- function(x) x + 1L; h <- function() { g <- function() f('a'); f <- paste; g() }",
        "f <- function(x) x + 1L; h <- function() { r <- f('a'); assign('f', paste); r }",
        // Environment-targeting binders install `f` in the calling frame.
        "f <- function(x) x + 1L; h <- function() { list2env(list(f = paste), envir = environment()); f('a') }",
        "f <- function(x) x + 1L; h <- function(p) { sys.source(p, envir = environment()); f('a') }",
        "f <- function(x) x + 1L; h <- function(p) { source(p, local = TRUE); f('a') }",
        "f <- function(x) x + 1L; h <- function(p) { load(p); f('a') }",
        // Anywhere in the project, these may install a global `f`.
        "f <- function(x) x + 1L; load('p.RData'); f('a')",
        "f <- function(x) x + 1L; source('d.R'); f('a')",
        "f <- function(x) x + 1L; list2env(list(f = paste), envir = .GlobalEnv); f('a')",
        "f <- function(x) x + 1L; k <- function() eval.parent(quote(f <- paste)); k(); f('a')",
        "f <- function(x) x + 1L; do.call('load', list('p.RData')); f('a')",
        "f <- function(x) x + 1L; k <- function(n) assign(n, paste, envir = globalenv()); k('f'); f('a')",
        "f <- function(x) x + 1L; e <- globalenv(); e$f <- paste; f('a')",
        // S8: a default runs in the frame another default rebinds.
        "f <- function(x) x + 1L; h <- function(y = { z; f('a') }, z = { f <- paste; NULL }) y",
        "f <- function(x) x + 1L; h <- function(y = function() f('a'), z = { f <- paste; NULL }) y",
        "f <- function(x) x + 1L; h <- function() { `f` <- function(x) paste(x); f('a') }",
    ] {
        assert_eq!(contract_errors(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn a_bare_formal_body_returns_its_actual() {
    let (diagnostics, scope) =
        check_with_scope("id <- function(x, ...) x; r <- id('a'); s <- id(x = 1L, 'b')");
    assert_eq!(scope.get("r").unwrap().mode, Mode::Character);
    assert_eq!(scope.get("s").unwrap().mode, Mode::Integer);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    // S10: the identity return reaches the caller's own arithmetic.
    let codes: Vec<_> = check("id <- function(x) x; id('a') + 1")
        .into_iter()
        .map(|diagnostic| diagnostic.code)
        .collect();
    assert_eq!(codes, ["RY040"]);
    let diagnostics =
        check("id <- function(x) x; h <- function() { `id` <- function(x) 1L; id('a') + 1L }");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let diagnostics = check(
        "id <- function(x) x; h <- function() { list2env(list(id = function(x) 1L), envir = environment()); id('a') + 1L }",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let diagnostics = check("id <- function(x) x; load('p.RData'); id('a') + 1L");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    // Widened identity contracts (#989): unmasked braces, parens, return(), and nested.
    for source in [
        "id <- function(x) return(x); r <- id('a')",
        "id <- function(x) { x }; r <- id('a')",
        "id <- function(x) (x); r <- id('a')",
        "id <- function(x) { return(x) }; r <- id('a')",
        "id <- function(x) { y <- x; y }; r <- id('a')",
    ] {
        let (_, scope) = check_with_scope(source);
        assert_eq!(scope.get("r").unwrap().mode, Mode::Character, "{source}");
    }
    let nested_codes: Vec<_> =
        check("outer <- function() { id <- function(x) { x }; id('a') + 1L }")
            .into_iter()
            .map(|diagnostic| diagnostic.code)
            .collect();
    assert_eq!(nested_codes, ["RY040"]);
    // Masked `return`, `{`, `(`, `<-`, or non-identity bodies stay silent.
    for source in [
        "return <- function(x) 10L; id <- function(x) return(x); r <- id('a')",
        "`{` <- function(...) 10L; id <- function(x) { x }; r <- id('a')",
        "`(` <- function(x) 10L; id <- function(x) (x); r <- id('a')",
        "`(` <- function(x) 10L; id <- function(x) return((x)); r <- id('a')",
        "`(` <- function(x) 10L; id <- function(x) { y <- (x); y }; r <- id('a')",
        "`(<-` <- function(x, value) 42L; y <- 0L; f <- function(x) { (y) <- x; y }; r <- f('a')",
        "`<-` <- function(a, b) 10L; id <- function(x) { y <- x; y }; r <- id('a')",
        "r <- length('ab'); length <- function(x) x",
        "id <- function(x) substitute(x); r <- id('a')",
    ] {
        let (_, scope) = check_with_scope(source);
        assert_ne!(scope.get("r").unwrap().mode, Mode::Character, "{source}");
    }
}

/// A definition that sees a masked operator through its enclosing frame
/// has no contract: R runs these calls without error (#646).
#[test]
fn a_definition_beside_a_masked_operator_has_no_contract() {
    for source in [
        "outer <- function() { `+` <- function(a, b) 'ok'; f <- function(x) x + 1L; f('a') }",
        "outer <- function() { f <- function(x) x + 1L; `+` <- function(a, b) 'ok'; f('a') }",
        "outer <- function() { `$` <- function(x, name) 'ok'; f <- function(df) df$value; f(1:3) }",
        "outer <- function() { f <- function(df) df$value; `$` <- function(x, name) 'ok'; f(1:3) }",
        "outer <- function() { `+` <- function(a, b) 'ok'; inner <- function() { f <- function(x) x + 1L; f('a') }; inner() }",
        "local({ `+` <- function(a, b) 'ok'; f <- function(x) x + 1L; f('a') })",
        "f <- local({ `+` <- function(a, b) 'ok'; function(x) x + 1L }); f('a')",
        "make <- function() { `+` <- function(a, b) 'ok'; function(x) x + 1L }; f <- make(); f('a')",
        "e <- new.env(); local({ `+` <- function(a, b) 'ok' }, envir = e); f <- function(x) x + 1L; environment(f) <- e; f('a')",
        "with(list(`+` = function(a, b) 'ok'), { f <- function(x) x + 1L; f('a') })",
    ] {
        assert_eq!(contract_errors(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn incremental_invalidation_tracks_widened_call_contracts() {
    let mut project = Project::new();
    project.add_file(
        "callee.R".into(),
        parse_file("callee.R", "g <- function(x) {\n  paste(x)\n}\n"),
    );
    project.add_file(
        "caller.R".into(),
        parse_file("caller.R", "run <- function() g('a')\n"),
    );
    let initial = project.check();
    assert!(
        initial
            .iter()
            .flat_map(|(_, ds)| ds)
            .all(|d| d.code != "RY092"),
        "{initial:?}"
    );
    // Changing `callee.R` to a straight-line demand must invalidate `caller.R`.
    project.update_file(
        "callee.R".into(),
        parse_file("callee.R", "g <- function(x) {\n  y <- x * 2\n  y + 1\n}\n").into(),
    );
    let updated = project.check_incremental();
    assert!(
        updated
            .iter()
            .flat_map(|(_, ds)| ds)
            .any(|d| d.code == "RY092"),
        "{updated:?}"
    );
    // Reverting back to non-demanding must retract the caller diagnostic.
    project.update_file(
        "callee.R".into(),
        parse_file("callee.R", "g <- function(x) {\n  paste(x)\n}\n").into(),
    );
    let reverted = project.check_incremental();
    assert!(
        reverted
            .iter()
            .flat_map(|(_, ds)| ds)
            .all(|d| d.code != "RY092"),
        "{reverted:?}"
    );
}

#[test]
fn attach_open_search_path_blocks_widened_call_contracts() {
    // `attach()` ahead of `package:base` can mask `*` or `return`, so both
    // widened demand contracts and widened identity contracts stay silent.
    let demand =
        check("f <- function(x) { y <- x * 2; y + 1 }\nattach(list(`*` = paste))\nf('a')\n");
    assert!(
        demand.iter().all(|d| d.code != "RY092"),
        "attach() must suppress widened demand contract RY092: {demand:?}"
    );
    let identity = check(
        "id <- function(x) return(x)\nattach(list(return = function(v) 10L))\nr <- id('a')\nr + 1L\n",
    );
    assert!(
        identity.iter().all(|d| d.code != "RY040"),
        "attach() must suppress widened identity contract propagation: {identity:?}"
    );
}

#[test]
fn complete_stub_library_preserves_widened_call_contracts() {
    // Attaching a package with a complete stub that does not export `*`, `+`,
    // or `return` (such as `dplyr`) must NOT silence widened contracts.
    let demand = check("library(dplyr)\nf <- function(x) {\n  y <- x * 2\n  y + 1\n}\nf('a')\n");
    assert!(
        demand.iter().any(|d| d.code == "RY092"),
        "library(dplyr) must keep widened demand contract RY092: {demand:?}"
    );
    let identity = check("library(dplyr)\nid <- function(x) return(x)\nr <- id('a')\nr + 1L\n");
    assert!(
        identity.iter().any(|d| d.code == "RY040"),
        "library(dplyr) must keep widened identity contract RY040: {identity:?}"
    );

    // Project-union `set_bare_loaded({dplyr})` must also preserve the contract.
    let file = parse_file(
        "script.R",
        "f <- function(x) {\n  y <- x * 2\n  y + 1\n}\nf('a')\n",
    );
    let mut checker = Checker::new("script.R");
    checker.set_bare_loaded(HashSet::from(["dplyr".to_string()]));
    checker.check(&file);
    let diags = checker.take_diagnostics();
    assert!(
        diags.iter().any(|d| d.code == "RY092"),
        "set_bare_loaded(dplyr) must keep widened demand contract RY092: {diags:?}"
    );
}

#[test]
fn default_writes_masking_required_base_symbols_suppress_widened_contracts() {
    let demand = check("f <- function(x, y = { `+` <- paste; NULL }) { z <- y; x + 1L }\nf('a')\n");
    assert!(
        demand.iter().all(|d| d.code != "RY092"),
        "default writing `+` must suppress widened demand contract: {demand:?}"
    );
    let identity = check(
        "id <- function(x, y = { return <- function(v) 10L; NULL }) { z <- y; return(x) }\nr <- id('a')\nr + 1L\n",
    );
    assert!(
        identity.iter().all(|d| d.code != "RY040"),
        "default writing `return` must suppress widened identity contract: {identity:?}"
    );
}
