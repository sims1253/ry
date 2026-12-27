//! Hover: the type at an identifier's use, and what a call head resolves to.

use ry_testkit::FixtureProject;
use serde_json::json;

use crate::harness::{file_uri, join_session, spawn_session};

/// The hover markdown at `line`:`character`, or `None` for a null result.
fn hover(
    session: &mut crate::harness::ClientSession,
    uri: &str,
    line: u32,
    character: u32,
) -> Option<String> {
    let result = session
        .request(
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character}
            }),
        )
        .unwrap();
    if result.is_null() {
        return None;
    }
    assert_eq!(result["contents"]["kind"], "markdown", "{result}");
    Some(result["contents"]["value"].as_str().unwrap().to_owned())
}

#[test]
fn hover_shows_the_type_an_identifier_has_at_each_use() {
    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("main.R", "").unwrap();
    let uri = file_uri(&fixture.path("main.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session
        .open(&uri, 1, "x <- 1L\ny <- x + 1L\nx <- \"s\"\nz <- x\n")
        .unwrap();

    let first = hover(&mut session, &uri, 1, 5).expect("a hover on the first read");
    assert!(first.contains("x: integer<len=1>"), "{first}");
    assert!(first.contains("Inferred."), "{first}");
    let second = hover(&mut session, &uri, 3, 5).expect("a hover on the second read");
    assert!(second.contains("x: character<len=1>"), "{second}");
    assert!(second.contains("Inferred."), "{second}");
    // Operators and literals have no use fact.
    assert_eq!(hover(&mut session, &uri, 1, 7), None);
    assert_eq!(hover(&mut session, &uri, 1, 9), None);

    // The range covers the identifier.
    let result = session
        .request(
            "textDocument/hover",
            json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 5}}),
        )
        .unwrap();
    assert_eq!(
        result["range"],
        json!({"start": {"line": 1, "character": 5}, "end": {"line": 1, "character": 6}})
    );
    join_session(session, server);
}

#[test]
fn hover_on_a_call_head_names_its_callee_and_result() {
    // A package, so its `R/` files share one namespace.
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("DESCRIPTION", "Package: demo\nVersion: 0.1.0\n")
        .unwrap();
    fixture.write_file("R/helpers.R", "").unwrap();
    fixture.write_file("R/main.R", "").unwrap();
    let helpers = file_uri(&fixture.path("R/helpers.R"));
    let main = file_uri(&fixture.path("R/main.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session
        .open(
            &helpers,
            1,
            "\nhelper <- function(a, b) {\n  paste(a, b)\n}\n",
        )
        .unwrap();
    session
        .open(
            &main,
            1,
            "v <- helper(1L, 2L)\nm <- nchar(\"ab\")\nw <- stats::sd(c(1, 2))\nq <- nosuch(1)\nf <- function(g) g(1)\n",
        )
        .unwrap();

    let project = hover(&mut session, &main, 0, 6).expect("a hover on a project call");
    assert!(project.contains("helper(a, b)"), "{project}");
    assert!(
        project.contains("Project function defined at `R/helpers.R:2`"),
        "{project}"
    );
    assert!(project.contains("Result here: `character"), "{project}");
    assert!(project.contains("(inferred)."), "{project}");

    let base = hover(&mut session, &main, 1, 6).expect("a hover on a base call");
    assert!(base.contains("From the base R stubs"), "{base}");
    assert!(base.contains("nchar(x"), "{base}");
    assert!(base.contains("Result here: `integer"), "{base}");
    assert!(base.contains("(declared, stub)."), "{base}");

    let qualified = hover(&mut session, &main, 2, 6).expect("a hover on a qualified call");
    assert!(qualified.contains("stats::sd(x"), "{qualified}");
    assert!(qualified.contains("From package `stats`"), "{qualified}");

    let unknown = hover(&mut session, &main, 3, 6).expect("a hover on an unknown call");
    assert!(
        unknown.contains("ry does not know this function"),
        "{unknown}"
    );
    assert!(unknown.contains("nosuch(...)"), "{unknown}");
    // Without a NAMESPACE the package may export or bind anything, so ry
    // attributes no reason here, as in `ry check --statistics`.
    assert!(unknown.ends_with("Result here: unknown."), "{unknown}");

    let local = hover(&mut session, &main, 4, 17).expect("a hover on a local callable");
    assert!(local.contains("g(...)"), "{local}");
    assert!(local.contains("local binding"), "{local}");
    join_session(session, server);
}

#[test]
fn hover_follows_edits() {
    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("main.R", "").unwrap();
    let uri = file_uri(&fixture.path("main.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session.open(&uri, 1, "x <- 1L\ny <- x\n").unwrap();
    let before = hover(&mut session, &uri, 1, 5).expect("a hover before the edit");
    assert!(before.contains("integer"), "{before}");
    session
        .change(&uri, 2, json!([{"text": "x <- TRUE\ny <- x\n"}]))
        .unwrap();
    let after = hover(&mut session, &uri, 1, 5).expect("a hover after the edit");
    assert!(after.contains("logical"), "{after}");
    join_session(session, server);
}

#[test]
fn hover_says_why_a_call_result_is_opaque() {
    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("main.R", "").unwrap();
    let uri = file_uri(&fixture.path("main.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session
        .open(
            &uri,
            1,
            "f <- function(x) print(x)\nn <- nchar(\"s\")\nq <- nosuch(1)\n",
        )
        .unwrap();
    let dispatch = hover(&mut session, &uri, 0, 17).expect("a hover on an S3 generic");
    assert!(
        dispatch.contains("because S3 dispatch is on a value of unknown class"),
        "{dispatch}"
    );
    let known = hover(&mut session, &uri, 1, 5).expect("a hover on a known call");
    assert!(!known.contains("because"), "{known}");
    let missing = hover(&mut session, &uri, 2, 5).expect("a hover on an unbound call");
    assert!(
        missing.contains("because no stub or definition covers this function"),
        "{missing}"
    );
    join_session(session, server);
}

#[test]
fn hover_names_the_s3_method_a_call_dispatches_to() {
    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("main.R", "").unwrap();
    let uri = file_uri(&fixture.path("main.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session
        .open(
            &uri,
            1,
            "print.foo <- function(x, ...) \"printed\"\n\
             obj <- structure(list(), class = \"foo\")\n\
             a <- print(obj)\n\
             f <- function(y) print(y)\n",
        )
        .unwrap();
    let selected = hover(&mut session, &uri, 2, 5).expect("a hover on a dispatching call");
    assert!(
        selected.contains("Dispatches to `print.foo` at `main.R:1`."),
        "{selected}"
    );
    let candidates = hover(&mut session, &uri, 3, 17).expect("a hover on an unknown receiver");
    assert!(
        candidates.contains("for this generic or its group generic:\n- `print.foo` at `main.R:1`"),
        "{candidates}"
    );
    join_session(session, server);
}

#[test]
fn hover_distinguishes_declared_and_inferred_facts() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file(
            "ry.toml",
            "[annotations.typehint]\nadopt = true\nversion = '0.1.0'\npaths = ['R/**']\n",
        )
        .unwrap();
    let source = "\
f <- function(x) {
  #| x integer
  1L
}
r <- f(1L)
v <- letters
m <- nchar(\"ab\")
";
    let path = fixture.write_file("R/main.R", source).unwrap();
    let uri = file_uri(&path);
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session.open(&uri, 1, source).unwrap();

    let call = hover(&mut session, &uri, 4, 5).expect("hover on call with typehint contract");
    assert!(
        call.contains("Declared contract: `(x: class[\"integer\"])`."),
        "{call}"
    );
    assert!(
        call.contains("Result here: `integer<len=1>` (inferred)."),
        "{call}"
    );

    let stub = hover(&mut session, &uri, 5, 6).expect("hover on stub constant read");
    assert!(stub.contains("letters: character<len=26>"), "{stub}");
    assert!(stub.contains("Declared (stub)."), "{stub}");

    let stub_call = hover(&mut session, &uri, 6, 6).expect("hover on stub call");
    assert!(stub_call.contains("(declared, stub)."), "{stub_call}");

    join_session(session, server);
}

#[test]
fn hover_handles_utf16_and_report_chunks() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("ry.toml", "[reports]\nenabled = true\n")
        .unwrap();
    // Line 0: prose with astral emoji
    // Line 1: ```{r}
    // Line 2: msg <- "😀"
    // Line 3: val <- paste0("😀", msg, "é")
    // Line 4: out <- val
    // Line 5: ```
    let source =
        "Note 😀\n```{r}\nmsg <- \"😀\"\nval <- paste0(\"😀\", msg, \"é\")\nout <- val\n```\n";
    let path = fixture.write_file("report.qmd", source).unwrap();
    let uri = file_uri(&path);
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session.open(&uri, 1, source).unwrap();

    // Hover `msg` after an astral emoji on line 3, UTF-16 col 20
    // (scalar col 19, UTF-8 byte col 22).
    let read_response = session
        .request(
            "textDocument/hover",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": 3, "character": 20}
            }),
        )
        .unwrap();
    assert_eq!(
        read_response["contents"]["kind"], "markdown",
        "{read_response}"
    );
    let read = read_response["contents"]["value"].as_str().unwrap();
    assert!(read.contains("msg: character<len=1>"), "{read}");
    assert!(read.contains("Inferred."), "{read}");
    assert_eq!(
        read_response["range"],
        json!({"start": {"line": 3, "character": 20}, "end": {"line": 3, "character": 23}})
    );

    // Hover `paste0` on line 3, UTF-16 col 7.
    let call = hover(&mut session, &uri, 3, 7).expect("hover on call head in qmd chunk");
    assert!(call.contains("paste0("), "{call}");

    // Hover prose outside any R chunk returns None.
    assert_eq!(hover(&mut session, &uri, 0, 0), None);
    join_session(session, server);
}
