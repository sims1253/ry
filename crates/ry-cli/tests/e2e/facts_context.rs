//! Cache identities and input safety for the structured facts exporter.

use std::fs;
use std::path::Path;

use ry_testkit::{CliOutput, ry};
use serde_json::Value;

fn run(root: &Path, files: &[&str]) -> CliOutput {
    ry!()
        .cwd(root)
        .args(["dump-facts", "--format", "json"])
        .args(files)
        .run()
}

fn dump(root: &Path, files: &[&str]) -> Value {
    let output = run(root, files);
    assert!(output.success(), "{output:?}");
    output.json()
}

fn file<'a>(dump: &'a Value, name: &str) -> &'a Value {
    dump["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| Path::new(file["path"].as_str().unwrap()).ends_with(name))
        .unwrap_or_else(|| panic!("missing {name}: {dump}"))
}

fn context<'a>(dump: &'a Value, source: &Value) -> &'a Value {
    dump["contexts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|context| context["id"] == source["context_id"])
        .expect("source refers to an exported context")
}

fn assert_context_changed(before: &Value, after: &Value, name: &str) {
    let old = file(before, name);
    let new = file(after, name);
    assert_eq!(
        old["source_hash"], new["source_hash"],
        "the target source is unchanged"
    );
    assert_ne!(
        old["context_id"], new["context_id"],
        "context changes must invalidate cached facts"
    );
}

#[test]
fn configuration_changes_invalidate_unchanged_source_context() {
    for (before, after) in [
        (
            "warn = ['RY040']\n[[rule-overrides]]\npaths = ['R/**']\nerror = ['RY040']\n",
            "warn = ['RY040']\n[[rule-overrides]]\npaths = ['R/**']\nignore = ['RY040']\n",
        ),
        ("globals = []\n", "globals = ['ambient']\n"),
        ("preview = false\n", "preview = true\n"),
        (
            "[reports]\nenabled = false\n",
            "[reports]\nenabled = true\n",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("R")).unwrap();
        fs::write(temp.path().join("R/main.R"), "x <- ambient\n").unwrap();
        fs::write(temp.path().join("ry.toml"), before).unwrap();
        let before = dump(temp.path(), &["R/main.R"]);
        fs::write(temp.path().join("ry.toml"), after).unwrap();
        let after = dump(temp.path(), &["R/main.R"]);
        assert_context_changed(&before, &after, "R/main.R");
        assert_ne!(
            context(&before, file(&before, "R/main.R"))["inputs"]["config_hash"],
            context(&after, file(&after, "R/main.R"))["inputs"]["config_hash"]
        );
    }
}

/// Path rule tables are exported in their configured order.
#[test]
fn structured_configuration_exports_path_rule_policy() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("main.R"), "x <- 1L\n").unwrap();
    fs::write(
        temp.path().join("ry.toml"),
        "[[rule-overrides]]\npaths = ['R/**']\nerror = ['RY040']\n[[rule-overrides]]\npaths = ['R/x.R']\nwarn = ['RY040']\n",
    )
    .unwrap();
    let facts = dump(temp.path(), &["main.R"]);
    assert_eq!(
        facts["configuration"]["effective"]["rule_overrides"],
        serde_json::json!([
            {"paths": ["R/**"], "error": ["RY040"], "warn": [], "ignore": []},
            {"paths": ["R/x.R"], "error": [], "warn": ["RY040"], "ignore": []},
        ])
    );
}

fn stub(mode: &str) -> String {
    serde_json::json!({
        "schema_version": "2", "package": "factspkg", "version": "test",
        "functions": {"value": {"params": [], "return": {"mode": mode, "length": "1"}}}
    })
    .to_string()
}

#[test]
fn rejects_latin1_instead_of_exporting_transcoded_byte_spans() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("latin1.R"), b"caf\xe9 <- 1L\n").unwrap();
    let output = run(temp.path(), &["latin1.R"]);
    assert!(!output.success());
    assert!(
        output.stdout().is_empty(),
        "an invalid input must not yield usable facts"
    );
    assert!(output.stderr().contains("latin1.R"), "{output:?}");
}

#[test]
fn repeated_runs_and_reversed_file_arguments_produce_identical_json() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("ry.toml"),
        "globals = [\"ambient_z\", \"ambient_a\"]\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("a.R"),
        "z <- 1L\na <- list(last = z, first = 2L)\n",
    )
    .unwrap();
    fs::write(temp.path().join("b.R"), "f <- function(x) { y <- x; y }\n").unwrap();
    let first = run(temp.path(), &["b.R", "a.R"]);
    assert!(first.success(), "{first:?}");
    for files in [["b.R", "a.R"], ["a.R", "b.R"]] {
        let repeated = run(temp.path(), &files);
        assert!(repeated.success(), "{repeated:?}");
        let (original, changed) = (first.stdout(), repeated.stdout());
        if original != changed {
            let difference = original
                .lines()
                .zip(changed.lines())
                .enumerate()
                .find(|(_, (old, new))| old != new);
            panic!("facts changed for {files:?}; first differing line: {difference:?}");
        }
    }
    let facts = first.json();
    let paths: Vec<_> = facts["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
    for path in paths {
        assert!(Path::new(path).is_absolute());
        // ry spells resolved paths without the Windows `\\?\` prefix.
        assert_eq!(
            ry_config::canonical_path(Path::new(path)).unwrap(),
            Path::new(path)
        );
    }
}

#[test]
fn namespace_import_changes_invalidate_unchanged_source() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("R")).unwrap();
    fs::write(
        temp.path().join("DESCRIPTION"),
        "Package: factsfixture\nVersion: 0.0.1\nImports: stats\n",
    )
    .unwrap();
    fs::write(temp.path().join("NAMESPACE"), "importFrom(stats, median)\n").unwrap();
    fs::write(temp.path().join("R/main.R"), "x <- 1L\n").unwrap();
    let before = dump(temp.path(), &["R/main.R"]);
    fs::write(temp.path().join("NAMESPACE"), "importFrom(stats, sd)\n").unwrap();
    let after = dump(temp.path(), &["R/main.R"]);
    assert_context_changed(&before, &after, "R/main.R");
    assert_ne!(
        context(&before, file(&before, "R/main.R"))["inputs"]["workspace_hash"],
        context(&after, file(&after, "R/main.R"))["inputs"]["workspace_hash"]
    );
}

#[test]
fn whole_import_changes_invalidate_unchanged_source() {
    // Both spellings import stats; only the whole-import set (which decides
    // whether stats masks base) differs.
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("R")).unwrap();
    fs::write(
        temp.path().join("DESCRIPTION"),
        "Package: factsfixture\nVersion: 0.0.1\nImports: stats\n",
    )
    .unwrap();
    fs::write(temp.path().join("NAMESPACE"), "import(stats)\n").unwrap();
    fs::write(temp.path().join("R/main.R"), "x <- 1L\n").unwrap();
    let before = dump(temp.path(), &["R/main.R"]);
    fs::write(
        temp.path().join("NAMESPACE"),
        "import(stats, except = \"sd\")\n",
    )
    .unwrap();
    let after = dump(temp.path(), &["R/main.R"]);
    assert_context_changed(&before, &after, "R/main.R");
    assert_ne!(
        context(&before, file(&before, "R/main.R"))["inputs"]["workspace_hash"],
        context(&after, file(&after, "R/main.R"))["inputs"]["workspace_hash"]
    );
}

#[test]
fn custom_stub_content_invalidates_context_without_a_version_change() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("stubs")).unwrap();
    fs::write(temp.path().join("ry.toml"), "typeshed = [\"stubs\"]\n").unwrap();
    fs::write(temp.path().join("main.R"), "x <- factspkg::value()\n").unwrap();
    fs::write(temp.path().join("stubs/factspkg.json"), stub("integer")).unwrap();
    let before = dump(temp.path(), &["main.R"]);
    fs::write(temp.path().join("stubs/factspkg.json"), stub("character")).unwrap();
    let after = dump(temp.path(), &["main.R"]);
    assert_context_changed(&before, &after, "main.R");
    assert_ne!(
        context(&before, file(&before, "main.R"))["inputs"]["typeshed"]["custom_hash"],
        context(&after, file(&after, "main.R"))["inputs"]["typeshed"]["custom_hash"]
    );
}

#[test]
fn another_analyzed_source_invalidates_the_shared_group_context() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("main.R"), "answer <- helper()\n").unwrap();
    fs::write(temp.path().join("helper.R"), "helper <- function() 1L\n").unwrap();
    let before = dump(temp.path(), &["main.R", "helper.R"]);
    fs::write(
        temp.path().join("helper.R"),
        "helper <- function() \"changed\"\n",
    )
    .unwrap();
    let after = dump(temp.path(), &["main.R", "helper.R"]);
    assert_context_changed(&before, &after, "main.R");
    assert_ne!(
        file(&before, "helper.R")["source_hash"],
        file(&after, "helper.R")["source_hash"]
    );
    assert_eq!(
        file(&after, "main.R")["context_id"],
        file(&after, "helper.R")["context_id"]
    );
}

#[test]
fn exporting_facts_does_not_execute_the_analyzed_source() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("main.R"),
        concat!(
            "writeLines(\"source was executed\", \"executed.txt\")\n",
            "stop(\"analysis must not execute this code\")\n",
        ),
    )
    .unwrap();
    let facts = dump(temp.path(), &["main.R"]);
    assert_eq!(facts["files"].as_array().unwrap().len(), 1);
    assert!(!temp.path().join("executed.txt").exists());
}

#[test]
fn unselected_shiny_marker_invalidates_ambient_binding_facts() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("fragment.R"), "x <- 1L\n").unwrap();
    let before = dump(temp.path(), &["fragment.R"]);
    let binding_names = |facts: &Value| {
        file(facts, "fragment.R")["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|scope| scope["kind"] == "top")
            .unwrap()["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|binding| binding["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(binding_names(&before), ["x"]);
    // The marker is deliberately outside the selected analysis sources.
    let marker = temp.path().join("app.R");
    fs::write(&marker, "# Shiny application marker\n").unwrap();
    let with_marker = dump(temp.path(), &["fragment.R"]);
    assert_context_changed(&before, &with_marker, "fragment.R");
    assert_eq!(
        binding_names(&with_marker),
        ["input", "output", "session", "x"]
    );
    assert_eq!(with_marker["files"].as_array().unwrap().len(), 1);
    fs::remove_file(marker).unwrap();
    let removed = dump(temp.path(), &["fragment.R"]);
    assert_context_changed(&with_marker, &removed, "fragment.R");
    assert_eq!(
        file(&before, "fragment.R")["context_id"],
        file(&removed, "fragment.R")["context_id"]
    );
    assert_eq!(binding_names(&before), binding_names(&removed));
}

// APFS rejects non-UTF-8 filenames (EILSEQ), so the fixture cannot exist on macOS.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn non_utf8_discovered_and_truncated_paths_return_explicit_errors() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let temp = tempfile::tempdir().unwrap();
    let filename = OsString::from_vec(b"source\xff.R".to_vec());
    fs::write(temp.path().join(filename), b"x <- 1L\n").unwrap();
    for config in ["[index]\nmax-file-bytes = 1\n", ""] {
        fs::write(temp.path().join("ry.toml"), config).unwrap();
        let output = run(temp.path(), &["."]);
        assert_eq!(
            output.code(),
            Some(1),
            "must report an input error: {output:?}"
        );
        assert!(output.stderr().contains("source"), "{output:?}");
        assert!(output.stdout().is_empty(), "must not emit unusable paths");
    }
}
