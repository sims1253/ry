//! Machine-applicable fixes as quick fixes (#817): the same edits
//! `ry check --output-format json` reports, offered through the protocol.

use crate::harness;

use harness::{ClientSession, file_uri, join_session, normalize_diagnostics, spawn_session};
use ry_testkit::FixtureProject;
use serde_json::{Value, json};
use std::process::Command;

/// One fix per rule that has one. The emoji puts a UTF-16 surrogate pair
/// before the RY060 token, so LSP and CLI columns differ.
const SOURCE: &str = "d <- data.frame(mpg = c(21, 22.8), disp = 1)
m <- c(\"😀\", d$mpgg)
f <- function(scale, x) scale * x
f(sclae = 2, x = 1)
x <- 1 # ry: ignore[RY999]
same <- 1L == 1L # ry: ignore[RY034]
";

const CODES: [&str; 4] = ["RY060", "RY090", "RY112", "RY113"];

fn fixture() -> (FixtureProject, String) {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("ry.toml", "warn = [\"RY113\"]\n")
        .unwrap();
    let uri = file_uri(&fixture.write_file("main.R", SOURCE).unwrap());
    (fixture, uri)
}

/// The CLI's JSON findings for `main.R`. Like the in-process server, the
/// child inherits this process's environment, reads the fixture's
/// `ry.toml` from its root, and uses the bundled stubs.
fn cli_findings(fixture: &FixtureProject) -> Vec<Value> {
    let output = Command::new(harness::ry_binary())
        .current_dir(fixture.root())
        .args(["check", "--output-format", "json", "--exit-zero", "main.R"])
        .output()
        .expect("run ry check");
    assert!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("CLI JSON output")
}

/// Byte offset of a 0-based line and a column counted in `unit`s; panics
/// on a column past the line's end or inside a character.
fn offset(text: &str, line: u64, column: u64, unit: fn(char) -> u64) -> usize {
    let start: usize = text
        .split_inclusive('\n')
        .take(line as usize)
        .map(str::len)
        .sum();
    let mut seen = 0;
    for (index, ch) in text[start..].char_indices() {
        if seen == column {
            return start + index;
        }
        assert!(
            seen < column && ch != '\n',
            "{line}:{column} is not in the text"
        );
        seen += unit(ch);
    }
    assert_eq!(seen, column, "{line}:{column} is not in the text");
    text.len()
}

fn utf16(ch: char) -> u64 {
    ch.len_utf16() as u64
}

fn scalar(_: char) -> u64 {
    1
}

/// A CLI edit position (1-based line, scalar column) as an LSP position.
fn lsp_position(text: &str, position: &Value) -> Value {
    let line = position["line"].as_u64().unwrap() - 1;
    let byte = offset(text, line, position["column"].as_u64().unwrap() - 1, scalar);
    let line_start = offset(text, line, 0, scalar);
    json!({"line": line, "character": text[line_start..byte].encode_utf16().count()})
}

/// `text` with one LSP edit applied.
fn apply(text: &str, edit: &Value) -> String {
    let at = |position: &Value| {
        offset(
            text,
            position["line"].as_u64().unwrap(),
            position["character"].as_u64().unwrap(),
            utf16,
        )
    };
    let (start, end) = (at(&edit["range"]["start"]), at(&edit["range"]["end"]));
    format!(
        "{}{}{}",
        &text[..start],
        edit["newText"].as_str().unwrap(),
        &text[end..]
    )
}

fn find(diagnostics: &[Value], code: &str) -> Value {
    diagnostics
        .iter()
        .find(|diagnostic| diagnostic["code"] == code)
        .unwrap_or_else(|| panic!("{code}: {diagnostics:?}"))
        .clone()
}

fn actions(session: &mut ClientSession, uri: &str, diagnostic: &Value) -> Vec<Value> {
    session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": {"uri": uri},
                "range": diagnostic["range"],
                "context": {"diagnostics": [diagnostic]}
            }),
        )
        .unwrap()
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The single edit of `action`, from `documentChanges` when versioned.
fn single_edit(action: &Value, uri: &str, version: Option<i32>) -> Value {
    let edits = match version {
        Some(version) => {
            let changes = &action["edit"]["documentChanges"];
            assert_eq!(
                changes[0]["textDocument"],
                json!({"uri": uri, "version": version}),
                "{action}"
            );
            changes[0]["edits"].clone()
        }
        None => action["edit"]["changes"][uri].clone(),
    };
    let edits = edits.as_array().unwrap();
    assert_eq!(edits.len(), 1, "{action}");
    edits[0].clone()
}

#[test]
fn quick_fixes_match_the_cli_and_clear_their_diagnostic() {
    for versioned in [false, true] {
        let (fixture, uri) = fixture();
        let cli = cli_findings(&fixture);
        let capabilities = json!({
            "workspace": {"workspaceEdit": {"documentChanges": versioned}},
            "textDocument": {"publishDiagnostics": {"dataSupport": true}}
        });
        let (mut session, server) = spawn_session(&[fixture.root()], capabilities, None);
        let mut version = 1;
        let publish = harness::open_published(&mut session, &uri, version, SOURCE);
        let mut diagnostics = normalize_diagnostics(&publish);

        for code in CODES {
            let expected = &find(&cli, code)["fixes"][0];
            let diagnostic = find(&diagnostics, code);
            let offered = actions(&mut session, &uri, &diagnostic);
            // The fix comes first, ahead of any suppression action.
            let action = offered
                .first()
                .unwrap_or_else(|| panic!("{code}: no actions for {diagnostic}"));
            assert_eq!(action["title"], expected["message"], "{code}: {offered:?}");
            assert_eq!(action["kind"], "quickfix");
            assert_eq!(
                action["isPreferred"],
                expected["applicability"] == "safe",
                "{code}"
            );
            assert_eq!(action["diagnostics"], json!([diagnostic]));
            let edit = single_edit(action, &uri, versioned.then_some(version));
            let cli_edit = &expected["edits"][0];
            assert_eq!(
                edit,
                json!({
                    "range": {
                        "start": lsp_position(SOURCE, &cli_edit["start"]),
                        "end": lsp_position(SOURCE, &cli_edit["end"]),
                    },
                    "newText": cli_edit["replacement"],
                }),
                "{code}"
            );

            // Applying the edit clears exactly that finding.
            version += 1;
            let fixed = apply(SOURCE, &edit);
            let after = harness::change_published(&mut session, &uri, version, &fixed);
            let after = normalize_diagnostics(&after);
            assert!(
                after.iter().all(|diagnostic| diagnostic["code"] != code),
                "{code}: {fixed}\n{after:?}"
            );
            // Restore the text; only the fresh diagnostics carry current fixes.
            version += 1;
            let restored = harness::change_published(&mut session, &uri, version, SOURCE);
            diagnostics = normalize_diagnostics(&restored);
        }
        join_session(session, server);
    }
}

/// Without diagnostic data the server cannot tell a fix is current, so it
/// offers none; suppression actions are unaffected.
#[test]
fn clients_without_diagnostic_data_get_no_fix_actions() {
    let (fixture, uri) = fixture();
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let publish = harness::open_published(&mut session, &uri, 1, SOURCE);
    let diagnostics = normalize_diagnostics(&publish);
    let diagnostic = find(&diagnostics, "RY060");
    assert!(diagnostic.get("data").is_none(), "{diagnostic}");
    // Nor is a fix the client made up honoured.
    let mut forged = diagnostic.clone();
    forged["data"] = json!({"fix": {"title": "forged", "safe": true, "edits": [
        {"range": diagnostic["range"], "newText": "x"}
    ]}});
    for diagnostic in [diagnostic, forged] {
        let titles: Vec<_> = actions(&mut session, &uri, &diagnostic)
            .iter()
            .map(|action| action["title"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            titles,
            [
                "Ignore RY060 on this line",
                "Ignore all diagnostics in this file"
            ]
        );
    }
    join_session(session, server);
}

/// A fix from an older analysis is never offered for the current text.
#[test]
fn stale_fixes_are_not_offered() {
    let (fixture, uri) = fixture();
    let capabilities = json!({"textDocument": {"publishDiagnostics": {"dataSupport": true}}});
    let (mut session, server) = spawn_session(&[fixture.root()], capabilities, None);
    let publish = harness::open_published(&mut session, &uri, 1, SOURCE);
    let stale = find(&normalize_diagnostics(&publish), "RY060");
    harness::change_published(&mut session, &uri, 2, &format!("\n{SOURCE}"));
    assert!(actions(&mut session, &uri, &stale).is_empty());
    join_session(session, server);
}

/// Clients may break lines at a lone `\r` where the server does not, so a
/// fix is withheld there; CRLF line ends keep it.
#[test]
fn a_lone_carriage_return_withholds_fixes() {
    let unused = "same <- 1L == 1L # ry: ignore[RY034]";
    for (ending, offered) in [("\r\n", true), (";\r", false)] {
        let (fixture, uri) = fixture();
        let text = format!("x <- 1{ending}{unused}\n");
        let capabilities = json!({"textDocument": {"publishDiagnostics": {"dataSupport": true}}});
        let (mut session, server) = spawn_session(&[fixture.root()], capabilities, None);
        let publish = harness::open_published(&mut session, &uri, 1, &text);
        let diagnostic = find(&normalize_diagnostics(&publish), "RY113");
        let titles: Vec<_> = actions(&mut session, &uri, &diagnostic)
            .iter()
            .map(|action| action["title"].clone())
            .collect();
        let expected = if offered {
            vec![json!("remove the unused ignore directive")]
        } else {
            vec![]
        };
        assert_eq!(titles, expected, "{ending:?}");
        join_session(session, server);
    }
}
