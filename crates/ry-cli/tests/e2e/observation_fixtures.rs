//! Replays the committed observed profile in `ry-testkit/testdata/observation`
//! against a fresh `ry dump-facts` export (#843). The profile records what
//! GNU R observes at scope exit; any `unsound` verdict is a ry bug or a stale
//! fixture.

use std::fs;
use std::path::{Path, PathBuf};

use ry_testkit::observation::{ConflictKind, Facts, Profile, Verdict, compare};
use ry_testkit::ry;

fn fixture_dir() -> PathBuf {
    // The same canonical form `dump-facts` writes, without `\\?\` on Windows.
    ry_config::canonical_path(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../ry-testkit/testdata/observation"),
    )
    .unwrap()
}

#[test]
fn committed_profile_has_no_unsound_conflicts() {
    let root = fixture_dir();
    let output = ry!().cwd(&root).args(["dump-facts", "."]).run();
    assert!(output.success(), "{output:?}");
    let facts: Facts = serde_json::from_value(output.json())
        .unwrap_or_else(|error| panic!("dump-facts output no longer parses: {error}"));
    let fixture = root.join("observed.json");
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&fixture).unwrap())
        .unwrap_or_else(|error| {
            panic!(
                "{} does not parse; see its README: {error}",
                fixture.display()
            )
        });
    let report = compare(&facts, profile, &root)
        .unwrap_or_else(|error| panic!("{} is invalid: {error}", fixture.display()));

    let conflict = |conflict| Verdict::Conflict { conflict };
    let expected = [
        // Byte 15, not scalar column 14: `é` is two bytes.
        ("unicode.R", 0, "y", Verdict::Agree),
        ("unicode.R", 0, "é", Verdict::Agree),
        ("unicode.R", 15, "x", Verdict::Agree),
        // Same byte offset in two files; each joins its own scope.
        ("same_a/pos.R", 5, "v", Verdict::Agree),
        ("same_b/pos.R", 5, "v", Verdict::Agree),
        ("same_b/pos.R", 5, "n", Verdict::Opportunity),
        ("null.R", 5, "x", Verdict::Agree),
        // Both exits of `early` are members of the integer|character union.
        ("exits.R", 9, "x", Verdict::Agree),
        // Only `fails(TRUE)`'s error exit sees the integer.
        ("exits.R", 84, "x", conflict(ConflictKind::UnmodelledPath)),
        ("active.R", 7, "v", conflict(ConflictKind::Artefact)),
        ("lengths.R", 8, "out", Verdict::Agree),
        ("lengths.R", 8, "acc", Verdict::Opportunity),
        ("lengths.R", 8, "i", Verdict::Opportunity),
        ("lengths.R", 0, "grow", Verdict::Unobserved),
    ];
    for (path, start, name, verdict) in expected {
        let found = report
            .bindings
            .iter()
            .find(|b| b.path == path && b.scope_start == Some(start) && b.name == name)
            .unwrap_or_else(|| panic!("no binding {path}@{start} {name}"));
        assert_eq!(found.verdict, verdict, "{path}@{start} {name}: {found:?}");
    }
    assert!(
        report.unmatched_files.is_empty() && report.unmatched_scopes.is_empty(),
        "{}",
        report.text_summary()
    );
    // Nothing in the fixtures is legitimately incomparable; a new enum value
    // or a stale source_hash would show up here.
    assert_eq!(report.summary.incomparable, 0, "{}", report.text_summary());
    assert!(!report.has_unsound(), "{}", report.text_summary());
}
