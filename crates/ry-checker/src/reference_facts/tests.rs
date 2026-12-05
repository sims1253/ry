use super::*;
use crate::Project;
use ry_core::{Mode, RParser};

fn file(source: &str) -> SourceFile {
    RParser::new().unwrap().parse("refs.R", source).unwrap()
}

fn facts(source: &str) -> ReferenceFacts {
    let mut checker = Checker::new("refs.R");
    checker.enable_reference_capture();
    checker.check(&file(source));
    checker.take_reference_facts()
}

fn named<'a>(facts: &'a ReferenceFacts, name: &str) -> Vec<&'a ReferenceRecord> {
    facts.references.iter().filter(|r| r.name == name).collect()
}

#[test]
fn eager_length_reference_uses_existing_local_and_formal_evidence() {
    for (source, name, mode, kind) in [
        (
            "x <- 1L\nbase::length(x)",
            "x",
            Mode::Integer,
            ReferenceDefinitionKind::Assignment,
        ),
        (
            "x <- 1L\nbase::length( # before\nx # after\n)",
            "x",
            Mode::Integer,
            ReferenceDefinitionKind::Assignment,
        ),
        (
            "f <- function(x) { base::length(x) }",
            "x",
            Mode::Opaque,
            ReferenceDefinitionKind::Formal,
        ),
        (
            "f <- function(x = 1L) { base::length(x) }",
            "x",
            Mode::Opaque,
            ReferenceDefinitionKind::Formal,
        ),
        (
            "é <- 1L\nbase::length(é)",
            "é",
            Mode::Integer,
            ReferenceDefinitionKind::Assignment,
        ),
    ] {
        let captured = facts(source);
        let read = named(&captured, name)[0];
        assert_eq!(
            read.resolution,
            ReferenceResolution::Resolved,
            "{source}: {captured:?}"
        );
        assert_eq!(read.type_at_reference.as_ref().unwrap().mode, mode);
        assert_eq!(&source[read.span.start..read.span.end], name);
        let definition = captured
            .definitions
            .iter()
            .find(|d| Some(d.id) == read.definition)
            .unwrap();
        assert_eq!(definition.kind, kind);
        assert_eq!(&source[definition.span.start..definition.span.end], name);
    }
}

#[test]
fn eager_length_reference_keeps_shape_and_provenance_exclusions() {
    for source in [
        "x <- 1L; length(x)",
        "x <- 1L; alias <- base::length; alias(x)",
        "x <- 1L; base::length(x = x)",
        "x <- 1L; base::length(x, x)",
        "x <- 1L; base::length(x, )",
        "x <- 1L; base::length(...)",
        "x <- 1L; base::length(..1)",
        "x <- 1L; base::length(x + 1L)",
        "x <- 1L; y <- base::length(x)",
        "x <- 1L; identity(base::length(x))",
        "x <- 1L; (base::length(x))",
        "x <- 1L; (base::length(x) # comment\n)",
        "x <- 1L; base::length((x))",
        "x <- 1L; (base::length)(x)",
        "x <- 1L; stats::length(x)",
        "x <- 1L; base:::length(x)",
        "x <- 1L; mutate(); base::length(x)",
        "f <- function(x) base::length(x); mutate()",
        "f <- function(x, `::`) base::length(x)",
        "f <- function(x) { x <- 1L; base::length(x) }",
        "x <- 1L; f <- function() base::length(x)",
        "f <- function(x) { x; base::length(x) }",
        "f <- function(x) { unknown; base::length(x) }",
        "lazy <- function(x) 1L; x <- 1L; lazy(x)",
        "x <- 1L; quote(base::length(x))",
        "x <- 1L; with(data, base::length(x))",
        "base::length(untracked)",
    ] {
        let captured = facts(source);
        let last = captured.references.last().unwrap();
        assert_ne!(
            last.resolution,
            ReferenceResolution::Resolved,
            "{source}: {captured:?}"
        );
        assert!(
            last.definition.is_none() && last.type_at_reference.is_none(),
            "{source}"
        );
    }
}

#[test]
fn eager_length_reference_ends_the_prefix_even_for_a_known_local() {
    for source in [
        "x <- 1L; base::length(x); x <- 2L; x",
        "f <- function(p = { x <- 'changed'; 1L }) { x <- 1L; base::length(p); x }",
    ] {
        let captured = facts(source);
        let argument = &captured.references[captured.references.len() - 2];
        assert_eq!(
            argument.resolution,
            ReferenceResolution::Resolved,
            "{source}: {captured:?}"
        );
        let suffix = captured.references.last().unwrap();
        assert_eq!(suffix.resolution, ReferenceResolution::Unsupported);
        assert!(suffix.definition.is_none() && suffix.type_at_reference.is_none());
        let callee = named(&captured, "base::length")[0];
        assert_eq!(callee.resolution, ReferenceResolution::Unsupported);
        assert!(callee.definition.is_none());
    }
}

#[test]
fn eager_length_reference_requires_shared_forcing_metadata() {
    let mut checker = Checker::new("refs.R");
    std::sync::Arc::make_mut(&mut checker.typeshed)
        .functions
        .get_mut("length")
        .unwrap()
        .force = None;
    checker.enable_reference_capture();
    checker.check(&file("x <- 1L; base::length(x)"));
    let captured = checker.take_reference_facts();
    assert_eq!(
        named(&captured, "x")[0].resolution,
        ReferenceResolution::Unsupported
    );
}

#[test]
fn eager_length_reference_is_deterministic_and_does_not_change_inference() {
    for source in [
        "é <- 1L; base::length(é); é <- 'changed'; é",
        "f <- function(p = { x <- 'changed'; 1L }) { x <- 1L; base::length(p); x }",
        "length.widget <- function(x) { marker <<- 'changed'; 1L }; f <- function(x) { base::length(x); marker }",
        "f <- function(x, `::`) base::length(x)",
    ] {
        let file = file(source);
        let mut plain = Checker::new("refs.R");
        let (plain_diagnostics, plain_scope) = plain.check_with_scope(&file);
        let mut captured = Checker::new("refs.R");
        captured.enable_reference_capture();
        let (captured_diagnostics, captured_scope) = captured.check_with_scope(&file);
        assert_eq!(plain_scope.bindings, captured_scope.bindings, "{source}");
        assert_eq!(
            format!("{plain_diagnostics:?}"),
            format!("{captured_diagnostics:?}"),
            "{source}"
        );
        let first = captured.take_reference_facts();
        captured.check(&file);
        assert_eq!(
            format!("{first:?}"),
            format!("{:?}", captured.take_reference_facts()),
            "{source}"
        );
    }
}

#[test]
fn library_capture_locates_the_first_parse_error() {
    let source = "x <- 1L\nx\n)\n";
    let parsed = file(source);
    let first_error = *parsed
        .parse_errors
        .iter()
        .min_by_key(|span| (span.start, span.end))
        .unwrap();
    let captured = facts(source);
    let reference = named(&captured, "x")[0];
    assert_eq!(reference.resolution, ReferenceResolution::Unsupported);
    assert_eq!(
        reference.blocker,
        Some(ReferenceBlocker {
            kind: "whole_scope",
            cause: "parse_error",
            span: Some(first_error),
            scope_span: whole_file_span(source),
        })
    );
}

#[test]
fn comments_do_not_end_a_supported_reference_prefix() {
    let source = "# header\nx <- 1L\n# before read\ny <- x\n# before function\nf <- function() {\n# local\nz <- 2L\nz\n# tail\n}\n# end\n";
    let captured = facts(source);
    assert_eq!(captured.references.len(), 2);
    for reference in &captured.references {
        assert_eq!(reference.resolution, ReferenceResolution::Resolved);
        assert_eq!(
            reference.type_at_reference.as_ref().unwrap().mode,
            Mode::Integer
        );
        assert_eq!(
            &source[reference.span.start..reference.span.end],
            reference.name
        );
    }
    let opaque = facts("x <- 1L\n# harmless\nmutate()\nx");
    assert_eq!(
        named(&opaque, "x")[0].resolution,
        ReferenceResolution::Unsupported
    );
}

#[test]
fn fixed_reference_panel_preserves_counts_and_inference() {
    let panel: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/corpus/reference-prefix-panel.json"
    ))
    .unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut sources: Vec<_> = panel["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            (
                case["name"].as_str().unwrap().to_string(),
                case["source"].as_str().unwrap().to_string(),
                case["references"].as_u64().unwrap() as usize,
                case["resolved"].as_u64().unwrap() as usize,
            )
        })
        .collect();
    for case in panel["files"].as_array().unwrap() {
        let path = case["path"].as_str().unwrap();
        sources.push((
            path.to_string(),
            std::fs::read_to_string(root.join(path)).unwrap(),
            case["references"].as_u64().unwrap() as usize,
            case["resolved"].as_u64().unwrap() as usize,
        ));
    }
    for (name, source, references, resolved) in sources {
        let file = file(&source);
        let mut plain = Checker::new("refs.R");
        let (plain_diagnostics, plain_scope) = plain.check_with_scope(&file);
        let mut captured = Checker::new("refs.R");
        captured.enable_reference_capture();
        let (captured_diagnostics, captured_scope) = captured.check_with_scope(&file);
        assert_eq!(plain_scope.bindings, captured_scope.bindings, "{name}");
        assert_eq!(
            format!("{plain_diagnostics:?}"),
            format!("{captured_diagnostics:?}"),
            "{name}"
        );
        let facts = captured.take_reference_facts();
        assert_eq!(facts.references.len(), references, "{name}");
        assert_eq!(
            facts
                .references
                .iter()
                .filter(|read| read.resolution == ReferenceResolution::Resolved)
                .count(),
            resolved,
            "{name}"
        );
        captured.check(&file);
        assert_eq!(
            format!("{facts:?}"),
            format!("{:?}", captured.take_reference_facts()),
            "{name}"
        );
    }
}

#[test]
fn ordered_reassignments_keep_each_read_at_its_installed_definition() {
    let source = "x <- 1L\nx\ny <- x\nx <- x\nx\nx <- 'later'\nx\ny\n";
    let facts = facts(source);
    let reads = named(&facts, "x");
    assert_eq!(reads.len(), 5);
    assert!(
        reads
            .iter()
            .all(|read| read.resolution == ReferenceResolution::Resolved)
    );
    assert_eq!(reads[0].definition, reads[1].definition);
    assert_eq!(reads[1].definition, reads[2].definition);
    assert_ne!(reads[2].definition, reads[3].definition);
    assert_ne!(reads[3].definition, reads[4].definition);
    for read in &reads[..4] {
        assert_eq!(read.type_at_reference.as_ref().unwrap().mode, Mode::Integer);
    }
    assert_eq!(
        reads[4].type_at_reference.as_ref().unwrap().mode,
        Mode::Character
    );
    let copied = named(&facts, "y")[0];
    assert_eq!(copied.resolution, ReferenceResolution::Resolved);
    assert_ne!(copied.definition, reads[0].definition);
    assert_eq!(
        copied.type_at_reference.as_ref().unwrap().mode,
        Mode::Integer
    );
}

#[test]
fn opaque_statements_preserve_only_the_proven_prefix() {
    for opaque in [
        "mutate()",
        "base::identity(1L)",
        "x + 1L",
        "if (flag) mutate()",
        "z <- { x; mutate() }",
    ] {
        let source = format!("x <- 1L\nx\n{opaque}\nx <- 2L\nx\n");
        let facts = facts(&source);
        let reads = named(&facts, "x");
        assert_eq!(
            reads[0].resolution,
            ReferenceResolution::Resolved,
            "{source}: {facts:?}"
        );
        assert_eq!(
            reads[0].type_at_reference.as_ref().unwrap().mode,
            Mode::Integer
        );
        for read in &reads[1..] {
            assert_eq!(
                read.resolution,
                ReferenceResolution::Unsupported,
                "{source}: {facts:?}"
            );
            assert!(read.definition.is_none() && read.type_at_reference.is_none());
        }
        assert_eq!(facts.definitions.len(), 1, "no later definition: {facts:?}");
    }
    let facts = facts("mutate()\nx <- 1L\nx\n");
    assert_eq!(
        named(&facts, "x")[0].resolution,
        ReferenceResolution::Unsupported
    );
}

#[test]
fn prefix_changes_do_not_rewrite_an_earlier_fact() {
    let original = facts("x <- 1L\ny <- x\n");
    for suffix in [
        "mutate()\ny\n",
        "base::identity(x)\ny\n",
        "if (flag) mutate()\ny\n",
    ] {
        let extended = facts(&format!("x <- 1L\ny <- x\n{suffix}"));
        let before = &original.references[0];
        let after = &extended.references[0];
        assert_eq!(before.span, after.span);
        assert_eq!(before.definition, after.definition);
        assert_eq!(before.type_at_reference, after.type_at_reference);
        assert_eq!(after.resolution, ReferenceResolution::Resolved);
    }
}

#[test]
fn reassignment_does_not_recover_after_formal_or_unknown_reads() {
    for source in [
        "f <- function(p) { x <- 1L; x; p; x <- 2L; x }",
        "x <- 1L; x; unknown_name; x <- 2L; x",
    ] {
        let facts = facts(source);
        let reads = named(&facts, "x");
        assert_eq!(reads[0].resolution, ReferenceResolution::Resolved);
        assert_eq!(reads[1].resolution, ReferenceResolution::Unsupported);
        assert!(reads[1].definition.is_none() && reads[1].type_at_reference.is_none());
    }
    let facts = facts("f <- function(p) { x <- 1L; x; p; x }");
    assert_eq!(
        named(&facts, "p")[0].resolution,
        ReferenceResolution::Resolved
    );
}

#[test]
fn deferred_functions_and_formal_writes_do_not_gain_prefix_evidence() {
    for source in [
        "f <- function() { x <- 1L; x }; mutate()",
        "f <- function() { x <- 1L; x }; f <- function() { 2L }",
        "f <- function(p) { p <- 1L; p }",
        "f <- function(p) { p; p <- 1L; p }",
        "f <- function() { x <- 1L; x }; if (flag) mutate()",
        "f <- function() { x <- 1L; x }; base::identity(1L)",
    ] {
        let facts = facts(source);
        assert!(
            facts
                .references
                .iter()
                .all(|read| read.resolution == ReferenceResolution::Unsupported),
            "{source}: {facts:?}"
        );
    }
}

#[test]
fn ordered_shadowing_keeps_unicode_sites_separate() {
    let source = "`空 白` <- 1L\n`空 白`\nf <- function() { `空 白` <- 'local'; `空 白`; `空 白` <- FALSE; `空 白` }\n`空 白`\n";
    let facts = facts(source);
    let reads = named(&facts, "`空 白`");
    assert_eq!(reads.len(), 4);
    assert_eq!(reads[0].definition, reads[3].definition);
    assert_ne!(reads[0].definition, reads[1].definition);
    assert_ne!(reads[1].definition, reads[2].definition);
    for (read, mode) in
        reads
            .iter()
            .zip([Mode::Integer, Mode::Character, Mode::Logical, Mode::Integer])
    {
        assert_eq!(read.resolution, ReferenceResolution::Resolved);
        assert_eq!(read.type_at_reference.as_ref().unwrap().mode, mode);
        assert_eq!(&source[read.span.start..read.span.end], "`空 白`");
    }
}

#[test]
fn reference_capture_uses_the_semantic_write_and_lookup() {
    let source = "x <- 1L\ny <- x\nz <- y\n";
    let facts = facts(source);
    assert_eq!(facts.references.len(), 2);
    for reference in &facts.references {
        assert_eq!(reference.resolution, ReferenceResolution::Resolved);
        assert_eq!(
            reference.type_at_reference.as_ref().unwrap().mode,
            Mode::Integer
        );
        let definition = facts
            .definitions
            .iter()
            .find(|d| Some(d.id) == reference.definition)
            .unwrap();
        assert_eq!(definition.name, reference.name);
        assert!(definition.span.end < reference.span.start);
        assert_eq!(
            &source[definition.span.start..definition.span.end],
            definition.name
        );
    }
}

#[test]
fn reference_capture_rejects_nonordinary_operators() {
    for source in [
        "x := 1L\ny <- x",
        "1L ->> x\ny <- x",
        "x <<- 1L\ny <- x",
        "x <- 1L\ny <- x + 1L",
    ] {
        let facts = facts(source);
        assert!(!facts.references.is_empty(), "{source}");
        assert!(
            facts
                .references
                .iter()
                .all(|r| r.resolution == ReferenceResolution::Unsupported
                    && r.definition.is_none()
                    && r.type_at_reference.is_none()),
            "{source}: {facts:?}"
        );
    }
}

#[test]
fn reference_capture_rejects_aliased_and_special_spellings() {
    for source in [
        "x <- 1L\n`x` <- 'later'\ny <- x",
        "x <- 1L\n`\\x78` <- 'later'\ny <- x",
        "base::x <- 1L\ny <- base::x",
        "f <- function(...) { x <- 1L; x }",
        "`<-` <- function(a, b) NULL\nx <- 1L\ny <- x",
    ] {
        let facts = facts(source);
        assert!(!facts.references.is_empty(), "{source}");
        assert!(
            facts
                .references
                .iter()
                .all(|r| r.resolution == ReferenceResolution::Unsupported
                    && r.definition.is_none()
                    && r.type_at_reference.is_none()),
            "{source}: {facts:?}"
        );
    }
}

#[test]
fn reference_capture_untracked_reads_are_permanent_effect_barriers() {
    for source in [
        "x <- 1L\ny <- missing_unlikely\nz <- x",
        "x <- 1L\ny <- sqrt\nz <- x",
        "outer <- 1L\nf <- function() { x <- 1L; y <- outer; z <- x }",
        "f <- function(p) { y <- p; x <- 1L; x }",
    ] {
        let facts = facts(source);
        let later = named(&facts, "x").last().copied().unwrap();
        assert_eq!(
            later.resolution,
            ReferenceResolution::Unsupported,
            "{source}: {facts:?}"
        );
        assert!(later.definition.is_none() && later.type_at_reference.is_none());
    }
}

#[test]
fn reference_capture_formal_identity_does_not_assert_default_type() {
    let source = "x <- 'outer'\nf <- function(x = 1L) { copied <- x; copied }";
    let facts = facts(source);
    let formal_read = named(&facts, "x")[0];
    assert_eq!(formal_read.resolution, ReferenceResolution::Resolved);
    assert_eq!(formal_read.type_at_reference, Some(RType::unknown()));
    let definition = facts
        .definitions
        .iter()
        .find(|d| Some(d.id) == formal_read.definition)
        .unwrap();
    assert_eq!(definition.kind, ReferenceDefinitionKind::Formal);
    assert_eq!(&source[definition.span.start..definition.span.end], "x");
    let copy = named(&facts, "copied")[0];
    assert_eq!(copy.resolution, ReferenceResolution::Unsupported);
    assert_eq!(copy.type_at_reference, None);
}

#[test]
fn reference_capture_formal_force_invalidates_earlier_bindings() {
    for source in [
        "f <- function(p) { x <- 1L; y <- p; z <- x }",
        "f <- function(p = { x <- 'changed'; 1L }) { x <- 1L; y <- p; z <- x }",
    ] {
        let facts = facts(source);
        let formal = named(&facts, "p")[0];
        assert_eq!(formal.resolution, ReferenceResolution::Resolved);
        assert_eq!(formal.type_at_reference, Some(RType::unknown()));
        let after = named(&facts, "x").last().copied().unwrap();
        assert_eq!(after.resolution, ReferenceResolution::Unsupported);
        assert!(after.definition.is_none() && after.type_at_reference.is_none());
    }
}

#[test]
fn reference_capture_outer_and_forward_bindings_are_not_local_definitions() {
    let facts = facts("x <- 'outer'\nf <- function() { before <- x; x <- 1L; after <- x }");
    let reads = named(&facts, "x");
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[0].resolution, ReferenceResolution::Unsupported);
    assert_eq!(reads[0].reason, Some("deferred_capture"));
    assert_eq!(reads[1].resolution, ReferenceResolution::Unsupported);
    assert!(reads[1].type_at_reference.is_none());
    let facts = self::facts("before <- later\nlater <- 1L\nmissing_name_unlikely");
    assert_eq!(
        named(&facts, "later")[0].resolution,
        ReferenceResolution::Unsupported
    );
    assert_eq!(
        named(&facts, "missing_name_unlikely")[0].resolution,
        ReferenceResolution::Unsupported
    );
    assert_eq!(
        self::facts("missing_name_unlikely").references[0].resolution,
        ReferenceResolution::Unresolved
    );
}

#[test]
fn reference_capture_unsafe_wrappers_reach_nested_occurrences() {
    for source in [
        "quote(function(p) { x <- 1L; x })",
        "with(data, function(p) p)",
        "data |> f(function(p) p)",
        "if (condition) { f <- function(p) p }",
        "f <- function(p = function(q) q) p",
    ] {
        let facts = facts(source);
        assert!(!facts.references.is_empty(), "{source}");
        for reference in &facts.references {
            // The last p in the final fixture is a supported own formal.
            if source.starts_with("f <-") && reference.name == "p" {
                continue;
            }
            assert_eq!(
                reference.resolution,
                ReferenceResolution::Unsupported,
                "{source}: {facts:?}"
            );
            assert!(reference.definition.is_none() && reference.type_at_reference.is_none());
        }
    }
}

#[test]
fn reference_capture_project_refreshes_even_when_diagnostics_are_cached() {
    let mut project = Project::new();
    project.add_file("refs.R".into(), file("x <- 1L\ny <- x"));
    project.check();
    project.enable_reference_capture();
    project.check();
    let first = project.take_reference_facts();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].1.references.len(), 1);
    project.check();
    let second = project.take_reference_facts();
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
}

#[test]
fn reference_capture_does_not_change_types_or_diagnostics() {
    let file = file("f <- function(x = 1L) { y <- x; y }\nf()\ny <- unknown_name");
    let mut plain = Checker::new("refs.R");
    let (plain_diagnostics, plain_scope) = plain.check_with_scope(&file);
    assert!(plain_scope.reference_provenance.is_none());
    assert!(plain.take_reference_facts().references.is_empty());
    let mut captured = Checker::new("refs.R");
    captured.enable_reference_capture();
    let (captured_diagnostics, captured_scope) = captured.check_with_scope(&file);
    assert_eq!(plain_scope.bindings, captured_scope.bindings);
    assert_eq!(
        format!("{plain_diagnostics:?}"),
        format!("{captured_diagnostics:?}")
    );
}

#[test]
fn reference_capture_conflicting_observations_fail_closed() {
    let source = file("x <- 1L\nx");
    let mut checker = Checker::new("refs.R");
    checker.enable_reference_capture();
    let (_, scope) = checker.check_with_scope(&source);
    let Stmt::Expr(Expr::Ident { span, .. }) = &source.stmts[1] else {
        unreachable!()
    };
    checker.observe_reference(
        "x",
        *span,
        &scope,
        Some(&RType::scalar(Mode::Character)),
        false,
    );
    let facts = checker.take_reference_facts();
    assert_eq!(
        facts.references[0].resolution,
        ReferenceResolution::Ambiguous
    );
    assert!(
        facts.references[0].definition.is_none() && facts.references[0].type_at_reference.is_none()
    );
}
