//! box::use module support. Caller fixtures under `testdata/box` carry a
//! `# expect:` or `# no-diag` marker on their first line and import modules
//! beside them or from `testdata/oracle/box_module`. The Rust tests below
//! cover what fixtures cannot express: project overlays, incremental checks,
//! symlinks, non-UTF-8 filenames, case-colliding module spellings, and the
//! module size limit.

use ry_checker::{Checker, Project, Severity};
use ry_core::types::Mode;
use ry_core::{RParser, SourceFile};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn parse(path: &Path, source: &str) -> SourceFile {
    let mut parser = RParser::new().unwrap();
    let parsed = parser.parse(&path.to_string_lossy(), source).unwrap();
    assert!(parsed.parse_errors.is_empty(), "{:?}", parsed.parse_errors);
    parsed
}

fn add(project: &mut Project, path: &Path, source: &str) {
    project.add_file(path.to_string_lossy().into_owned(), parse(path, source));
}

fn codes(path: &Path, source: &str) -> Vec<String> {
    let mut checker = Checker::new(&path.to_string_lossy());
    let mut codes: Vec<String> = checker
        .check(&parse(path, source))
        .iter()
        .map(|diagnostic| diagnostic.code.to_string())
        .collect();
    codes.sort();
    codes
}

fn has(diagnostics: &[ry_checker::diagnostics::Diagnostic], code: &str) -> bool {
    diagnostics.iter().any(|diagnostic| diagnostic.code == code)
}

/// The sorted codes a caller fixture expects, or `None` for a module.
fn expected_codes(source: &str) -> Option<Vec<String>> {
    let marker = source.lines().next()?.strip_prefix('#')?.trim();
    if marker == "no-diag" {
        return Some(Vec::new());
    }
    let mut codes: Vec<String> = marker
        .strip_prefix("expect:")?
        .split([',', ' '])
        .filter(|code| !code.is_empty())
        .map(str::to_string)
        .collect();
    codes.sort();
    Some(codes)
}

fn fixture_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            fixture_files(&path, files);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "R" || extension == "r")
        {
            files.push(path);
        }
    }
}

#[test]
fn box_fixtures() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/box");
    let mut files = Vec::new();
    fixture_files(&root, &mut files);
    files.sort();
    let mut callers = 0;
    let mut failures = BTreeMap::new();
    for path in files {
        let source = fs::read_to_string(&path).unwrap();
        let Some(expected) = expected_codes(&source) else {
            continue;
        };
        callers += 1;
        let mut checker = Checker::new(&path.to_string_lossy());
        let diagnostics = checker.check(&parse(&path, &source));
        // Attached and member box calls carry no call-site binding evidence;
        // a local function shadowing the attachment may still explain RY040.
        let path_str = path.to_string_lossy();
        assert!(
            diagnostics.iter().all(|d| {
                d.related
                    .iter()
                    .all(|r| r.path == path_str.as_ref() && !matches!(d.code, "RY090" | "RY091"))
            }),
            "{}: {diagnostics:?}",
            path.display()
        );
        let mut found: Vec<String> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.code.to_string())
            .collect();
        found.sort();
        if found != expected {
            let name = path.strip_prefix(&root).unwrap().display().to_string();
            let details: Vec<String> = diagnostics
                .iter()
                .map(|diagnostic| {
                    let line = diagnostic.span.line + 1;
                    format!("{line}: {} {}", diagnostic.code, diagnostic.message)
                })
                .collect();
            failures.insert(name, (expected, details));
        }
    }
    assert!(callers > 0, "no caller fixtures under {}", root.display());
    assert!(failures.is_empty(), "(expected, found): {failures:#?}");
}

#[test]
fn missing_relative_modules_warn_only_on_the_path() {
    let root = tempfile::tempdir().unwrap();
    let caller = root.path().join("src/run.R");
    fs::create_dir(caller.parent().unwrap()).unwrap();
    let source = "box::use(./mod/nomodule,\n  m = ../missing[foo, bar])\nfoo\nbar\nm$other()\n";
    fs::write(&caller, source).unwrap();
    let mut checker = Checker::new(&caller.to_string_lossy());
    let diagnostics = checker.check(&parse(&caller, source));
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    for (diagnostic, path) in diagnostics.iter().zip(["./mod/nomodule", "../missing"]) {
        assert_eq!(diagnostic.code, "RY131");
        assert_eq!(diagnostic.severity, Severity::Warning);
        assert_eq!(diagnostic.message, format!("box module `{path}` not found"));
        assert_eq!(&source[diagnostic.span.start..diagnostic.span.end], path);
    }
}

#[test]
fn each_relative_module_spelling_resolves() {
    for name in ["mod.r", "mod.R", "mod/__init__.r", "mod/__init__.R"] {
        let root = tempfile::tempdir().unwrap();
        let caller = root.path().join("run.R");
        let module = root.path().join(name);
        fs::create_dir_all(module.parent().unwrap()).unwrap();
        fs::write(module, "foo <- 1L\n").unwrap();
        assert!(
            codes(&caller, "box::use(./mod[foo])\nfoo\n").is_empty(),
            "{name}"
        );
        assert_eq!(
            codes(&caller, "box::use(./mod[other])\n"),
            ["RY118"],
            "{name}"
        );
    }
}

// Unix reports ENOTDIR for this lookup. Other platforms may return NotFound.
#[cfg(unix)]
#[test]
fn a_non_directory_in_the_module_path_stays_opaque() {
    let root = tempfile::tempdir().unwrap();
    let caller = root.path().join("run.R");
    fs::write(root.path().join("mod"), "not a directory").unwrap();
    assert!(codes(&caller, "box::use(./mod/hello)\n").is_empty());
}

#[test]
fn unsaved_module_buffers_preempt_a_missing_file_warning() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("mod/__init__.R");
    let caller = root.path().join("run.R");
    let source = "box::use(./mod[foo])\nfoo\n";
    fs::write(&caller, source).unwrap();
    let mut project = Project::new();
    add(&mut project, &caller, source);
    project.set_open_buffer_paths([module.to_string_lossy().into_owned()].into());
    assert!(project.check()[0].1.is_empty());
    add(&mut project, &module, "foo <- 1L\n");
    assert!(project.check()[0].1.is_empty());
    assert!(!module.exists());
}

#[test]
fn a_virtual_document_has_no_directory_for_relative_imports() {
    assert!(codes(Path::new("untitled:Untitled-1"), "box::use(./missing)\n").is_empty());
}

/// What the fixture runner's code comparison cannot see: RY118 names the
/// decoded member, and a plain import binds an opaque module object.
#[test]
fn box_fixtures_decode_missing_members_and_bind_opaque_objects() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/box");
    let check = |name: &str| {
        let path = root.join(name);
        let source = fs::read_to_string(&path).unwrap();
        Checker::new(&path.to_string_lossy()).check_with_scope(&parse(&path, &source))
    };
    let (diagnostics, _) = check("members_missing.R");
    let messages: Vec<&str> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(messages, ["box module does not export `missing`"; 6]);
    let (_, scope) = check("objects_and_selections.R");
    assert_eq!(scope.get("hello").unwrap().mode, Mode::Opaque);
}

/// Kept out of the caller fixtures: the cloned-scope reference that the
/// journal parity test walks over `testdata` does not join box provenance.
#[test]
fn branch_joins_keep_box_provenance_only_when_paths_agree() {
    let caller = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/box/branches.R");
    let check = |before: &str, then: &str, else_: &str, after: &str| {
        let source = format!(
            "{before}\nif (runif(1) > 0.5) {{\n  box::use({then})\n}} else {{\n  box::use({else_})\n}}\n{after}\n"
        );
        codes(&caller, &source)
    };
    let int = "./modules/int_function";
    let text = "./modules/text_function";
    // Agreeing paths replace the earlier object or attachment.
    let objects = check(
        &format!("box::use(m = {int})"),
        &format!("m = {text}"),
        &format!("m = {text}"),
        "m$foo() + 1L",
    );
    assert_eq!(objects, ["RY040"]);
    let attachments = check(
        &format!("box::use({int}[foo])"),
        &format!("{text}[foo]"),
        &format!("{text}[foo]"),
        "foo() + 1L",
    );
    assert_eq!(attachments, ["RY040"]);
    // Disagreeing paths leave calls through the name opaque.
    let either = check(
        "",
        &format!("{int}[foo]"),
        &format!("{text}[foo]"),
        "foo() + 1L",
    );
    assert_eq!(either, Vec::<String>::new());
}

#[test]
fn project_module_overlay_replaces_disk_inventory_on_incremental_check() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("mod/hello.r");
    fs::create_dir_all(module.parent().unwrap()).unwrap();
    fs::write(&module, "foo <- 1L\n").unwrap();
    let caller = root.path().join("run.R");
    let mut project = Project::new();
    add(&mut project, &module, "foo <- 1L\n");
    add(
        &mut project,
        &caller,
        "box::use(./mod/hello[foo, bar])\nfoo\nbar\n",
    );
    let first = project.check();
    assert!(has(&first[1].1, "RY118"));
    project.update_file(
        module.to_string_lossy().into_owned(),
        Arc::new(parse(&module, "foo <- 1L\nbar <- 2L\n")),
    );
    let second = project.check_incremental();
    assert!(!has(&second[1].1, "RY118"));
    let cold = project.check();
    assert_eq!(second, cold, "warm importers must match a cold inventory");
    project.remove_file(&module.to_string_lossy());
    fs::remove_file(&module).unwrap();
    let missing = project.check_incremental();
    assert!(!has(&missing[0].1, "RY118"));
    assert!(has(&missing[0].1, "RY131"));
    assert_eq!(missing, project.check());
}

#[test]
fn nested_module_overlay_edits_reach_importers_on_incremental_check() {
    let root = tempfile::tempdir().unwrap();
    let leaf = root.path().join("leaf.r");
    let caller = root.path().join("run.R");
    fs::write(
        root.path().join("mid.r"),
        "box::use(./leaf[foo])\nbox::export(foo)\n",
    )
    .unwrap();
    let mut project = Project::new();
    add(&mut project, &leaf, "foo <- function() 1L\n");
    add(&mut project, &caller, "box::use(./mid[foo])\nfoo() + 1L\n");
    assert!(!has(&project.check()[1].1, "RY040"));
    project.update_file(
        leaf.to_string_lossy().into_owned(),
        Arc::new(parse(&leaf, "foo <- function() 'text'\n")),
    );
    let warm = project.check_incremental();
    assert!(has(&warm[1].1, "RY040"), "{:#?}", warm[1].1);
    assert_eq!(warm, project.check(), "warm and cold results agree");
}

#[test]
fn project_module_overlays_are_used_unless_r_cannot_parse_them() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("mod.r");
    let caller = root.path().join("run.R");
    // An unsaved module is read from its buffer, including one beyond the
    // size limit for disk reads, and a spaced `box :: use` still marks the
    // caller as an importer.
    let large = format!("foo <- 1L\n{}\n", " ".repeat(1_048_577));
    for source in ["foo <- 1L\n", large.as_str()] {
        let mut project = Project::new();
        add(&mut project, &module, source);
        add(
            &mut project,
            &caller,
            "box :: use(./mod[foo, missing])\nfoo\n",
        );
        assert!(has(&project.check()[1].1, "RY118"));
    }
    for boundary in ["bom", "invalid_utf8"] {
        let mut file = parse(&module, "foo <- 1L\n");
        if boundary == "bom" {
            file.leading_bom = true;
        } else {
            file.invalid_utf8 = vec![ry_core::Span::default()];
        }
        let mut project = Project::new();
        project.add_file(module.to_string_lossy().into_owned(), file);
        add(
            &mut project,
            &caller,
            "box::use(./mod[foo, missing])\nfoo\n",
        );
        let result = project.check();
        assert!(result[1].1.is_empty(), "{boundary}: {:#?}", result[1].1);
    }
}

#[test]
fn ordinary_box_text_does_not_invalidate_unrelated_project_files() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a.R");
    let b = root.path().join("b.R");
    let mut project = Project::new();
    add(&mut project, &a, "x <- 1L # toolbox text\n");
    add(&mut project, &b, "boxplot(1:3)\n");
    project.check();
    assert_eq!(project.emit_count, 2);
    project.update_file(
        a.to_string_lossy().into_owned(),
        Arc::new(parse(&a, "x <- 2L # toolbox text\n")),
    );
    let warm = project.check_incremental();
    assert_eq!(project.emit_count, 1, "unrelated file stays cached");
    assert_eq!(warm, project.check(), "warm and cold results agree");
}

#[test]
fn open_buffers_outside_the_project_hide_their_disk_modules() {
    let root = tempfile::tempdir().unwrap();
    let module = root.path().join("mod.r");
    let caller = root.path().join("run.R");
    fs::write(&module, "foo <- 1L\n").unwrap();
    for open in [false, true] {
        let mut project = Project::new();
        add(
            &mut project,
            &caller,
            "box::use(./mod[foo, missing])\nfoo\n",
        );
        if open {
            project.set_open_buffer_paths([module.to_string_lossy().into_owned()].into());
        }
        let result = project.check();
        assert_eq!(
            has(&result[0].1, "RY118"),
            !open,
            "open={open}: {:#?}",
            result[0].1
        );
    }
}

#[test]
fn module_size_and_spelling_limits_never_select_another_file() {
    let root = tempfile::tempdir().unwrap();
    let caller = root.path().join("run.R");
    // When both spellings exist, box loads the lowercase `.r`.
    fs::write(root.path().join("mod.r"), "lower <- 1L\n").unwrap();
    fs::write(root.path().join("mod.R"), "upper <- 2L\n").unwrap();
    if fs::read_dir(root.path()).unwrap().count() != 2 {
        return; // a case-insensitive filesystem cannot hold both spellings
    }
    assert_eq!(
        codes(&caller, "box::use(./mod[lower])\nlower\n"),
        Vec::<String>::new()
    );
    assert_eq!(codes(&caller, "box::use(./mod[upper])\n"), ["RY118"]);
    // An oversized or unreadable preferred module is opaque; `.R` would
    // describe a different module.
    let source = "box::use(./mod[foo, missing])\nfoo() + 1L\n";
    fs::write(root.path().join("mod.R"), "foo <- function() 'wrong'\n").unwrap();
    fs::write(root.path().join("mod.r"), vec![b' '; 1_048_577]).unwrap();
    assert_eq!(codes(&caller, source), Vec::<String>::new());
    fs::write(root.path().join("mod.r"), [0xffu8]).unwrap();
    assert_eq!(codes(&caller, source), Vec::<String>::new());
    fs::remove_file(root.path().join("mod.r")).unwrap();
    assert_eq!(codes(&caller, source), ["RY040", "RY118"]);
}

#[cfg(unix)]
#[test]
fn unsaved_module_overlay_matches_symlinked_caller_root() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let actual = root.path().join("real");
    fs::create_dir(&actual).unwrap();
    let alias = root.path().join("alias");
    symlink(&actual, &alias).unwrap();
    let module = actual.join("unsaved.r");
    let mut project = Project::new();
    add(&mut project, &module, "foo <- function() 1L\n");
    add(
        &mut project,
        &alias.join("run.R"),
        "box::use(./unsaved[foo, missing])\nfoo()\n",
    );
    assert!(has(&project.check()[1].1, "RY118"));
    assert!(
        !module.exists(),
        "the editor overlay must not write the module"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_modules_resolve_imports_beside_their_target() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("lib")).unwrap();
    let target = root.path().join("lib/mod.r");
    let module_source = "box::use(./dep[f])\nbox::export(f)\n";
    fs::write(&target, module_source).unwrap();
    fs::write(root.path().join("lib/dep.r"), "f <- function() 1L\n").unwrap();
    fs::write(root.path().join("dep.r"), "f <- function() 'wrong'\n").unwrap();
    let link = root.path().join("link.r");
    symlink(&target, &link).unwrap();
    let caller = root.path().join("run.R");
    let source = "box::use(./link[f])\nf() + 1L\n";
    assert_eq!(codes(&caller, source), Vec::<String>::new(), "disk");
    // An overlay reached through the link resolves the same way.
    let mut project = Project::new();
    add(&mut project, &link, module_source);
    add(&mut project, &caller, source);
    let result = project.check();
    assert!(!has(&result[1].1, "RY040"), "overlay: {:#?}", result[1].1);
}

// APFS rejects non-UTF-8 filenames (EILSEQ), so the fixture cannot exist on macOS.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn unsaved_unicode_module_overlay_does_not_borrow_raw_filename_source() {
    use std::os::unix::ffi::OsStringExt;

    let root = tempfile::tempdir().unwrap();
    let raw = root
        .path()
        .join(std::ffi::OsString::from_vec(b"bad\xff.r".to_vec()));
    let unicode = root.path().join("bad�.r");
    let caller = root.path().join("run.R");
    fs::write(&raw, "answer <- function() 'wrong'\n").unwrap();
    fs::write(&unicode, "answer <- function() 'disk is stale'\n").unwrap();
    for reverse in [false, true] {
        let mut raw_file = parse(&raw, "answer <- function() 'wrong'\n");
        raw_file.native_path = Some(raw.clone());
        let mut files = vec![
            (raw.to_string_lossy().into_owned(), raw_file),
            (
                unicode.to_string_lossy().into_owned(),
                parse(&unicode, "answer <- function() 1L\n"),
            ),
        ];
        if reverse {
            files.reverse();
        }
        let mut project = Project::new();
        for (path, file) in files {
            project.add_file(path, file);
        }
        add(
            &mut project,
            &caller,
            "box::use(m = ./`bad�`)\nm$answer() + 1L\n",
        );
        let checked = project.check();
        let diagnostics = &checked.last().unwrap().1;
        assert!(
            !has(diagnostics, "RY040"),
            "reverse={reverse}: {diagnostics:#?}"
        );
    }
}

#[test]
fn box_package_missing_exports_respect_completeness_and_degradation() {
    let root = tempfile::tempdir().unwrap();
    let caller = root.path().join("run.R");

    // 1. Complete embedded stub (`dplyr`, `partial: false`): missing attach-list
    // and `$` member emit RY118, while exported functions and lazydata stay quiet.
    let mut project = Project::new();
    add(
        &mut project,
        &caller,
        "box::use(dplyr[filtr, filter, starwars])\nbox::use(dplyr)\nd <- data.frame(mpg = c(21, 22.8))\ndplyr$filter(d, mpg > 21)\ndplyr$filtr(d)\n",
    );
    let diags = &project.check()[0].1;
    let ry118: Vec<&str> = diags
        .iter()
        .filter(|d| d.code == "RY118")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        ry118,
        vec![
            "package `dplyr` does not export `filtr`",
            "package `dplyr` does not export `filtr`",
        ],
        "{diags:#?}"
    );

    // 2. Partial user stub (`partial: true`) stays silent.
    let partial_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "partialpkg",
            "version": "0.1.0",
            "partial": true,
            "functions": {
                "ok": {"params": ["x"], "return": {"mode": "integer", "length": "1"}}
            }
        }"#,
    )
    .unwrap();
    let mut partial_project = Project::new();
    partial_project.set_user_stubs(Arc::new(std::collections::BTreeMap::from([(
        "partialpkg".to_string(),
        partial_stub,
    )])));
    add(
        &mut partial_project,
        &caller,
        "box::use(partialpkg[missing])\nbox::use(partialpkg)\npartialpkg$missing()\n",
    );
    assert!(
        !has(&partial_project.check()[0].1, "RY118"),
        "partial stub must not emit RY118"
    );

    // 3. Degraded embedded stub (version drift) stays silent on missing exports.
    let mut drifted = Project::new();
    drifted.set_degraded_stubs(std::collections::BTreeSet::from(["dplyr".to_string()]));
    add(
        &mut drifted,
        &caller,
        "box::use(dplyr[filtr])\nbox::use(dplyr)\ndplyr$filtr()\n",
    );
    assert!(
        !has(&drifted.check()[0].1, "RY118"),
        "drifted stub must not emit RY118"
    );

    // 4. `base` has no NAMESPACE file and its flattened stub stays conservative
    // until #1066 lands per-package standard-package ownership.
    let mut base_project = Project::new();
    add(
        &mut base_project,
        &caller,
        "box::use(base[definitely_not_exported])\n",
    );
    assert!(!has(&base_project.check()[0].1, "RY118"));

    // 5. Unaudited embedded stubs (e.g. `stringr`, whose lazydata datasets such
    // as `words` are not yet enumerated) stay open (no false RY118).
    let mut stringr_project = Project::new();
    add(
        &mut stringr_project,
        &caller,
        "box::use(stringr[words, fruit, sentences])\nbox::use(stringr)\nstringr$words\n",
    );
    assert!(
        !has(&stringr_project.check()[0].1, "RY118"),
        "unaudited stringr stub must not emit false RY118 for lazydata"
    );

    // 6. A user stub opting in with `"exports_complete": true` enables RY118.
    let complete_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "completepkg",
            "version": "0.1.0",
            "exports_complete": true,
            "functions": {
                "ok": {"params": ["x"], "return": {"mode": "integer", "length": "1"}}
            }
        }"#,
    )
    .unwrap();
    let mut complete_project = Project::new();
    complete_project.set_user_stubs(Arc::new(std::collections::BTreeMap::from([(
        "completepkg".to_string(),
        complete_stub,
    )])));
    add(
        &mut complete_project,
        &caller,
        "box::use(completepkg[ok, typo])\nbox::use(completepkg)\ncompletepkg$typo()\n",
    );
    let complete_diags = &complete_project.check()[0].1;
    let complete_ry118: Vec<&str> = complete_diags
        .iter()
        .filter(|d| d.code == "RY118")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        complete_ry118,
        vec![
            "package `completepkg` does not export `typo`",
            "package `completepkg` does not export `typo`",
        ],
        "{complete_diags:#?}"
    );
}
