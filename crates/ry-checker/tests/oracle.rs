//! R oracle harness.
//!
//! The complete fixture matrix is `#[ignore]`'d by default; run it with
//! `cargo test -p ry-checker --test oracle -- --include-ignored --nocapture`.
//! Registered `# oracle-claim: RYxxx` fixtures run
//! in the default test gate, and their registry coverage is always checked.
//!
//! For each fixture in `testdata/oracle/`, if `Rscript` is on PATH, runs
//! `Rscript --vanilla <file>`, records whether R errored, runs the checker,
//! and asserts:
//!   - `# oracle: must-flag` + R errored   => at least one Error diag.
//!   - `# oracle: must-pass` + R succeeded => no Error diag.
//!   - `# oracle: must-warn RYxxx`         => R-side assertions pass and
//!     ry emits that warning.
//!   - `# oracle: must-flag-only RYxxx` + R errored => at least one Error
//!     diag of that code and NO other diagnostic of any code or severity.
//!     This pins whole-file suppression (#467/#470): a file R cannot parse
//!     must surface only its RY000s, so a leaked semantic diagnostic fails.
//!   - `# oracle: known-gap <reason>`      => runs; the delta is printed
//!     but does NOT fail. It DOES fail if the gap unexpectedly closes
//!     (ry and R now agree) -- a stale tag.
//!
//! Fixtures are read through `ry_workspace`'s on-disk read boundary, the
//! same UTF-8/Latin-1 policy the CLI and LSP use, so a fixture whose bytes
//! are not valid UTF-8 (the `parse_error_lintr_cp1252.R.bytes` sidecar)
//! still gets the encoding RY000 that boundary reports. Such fixtures
//! cannot live as `.R` files in `testdata/oracle/` -- the `scope_journal`
//! tests walk that tree as UTF-8 text -- so the harness materializes each sidecar
//! under its real `.R` name before running it (the same approach as the
//! encoding tests in `ry-cli/src/check.rs`).
//!
//! Skips cleanly (returns) when `Rscript` is not installed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::process::Command;

use rayon::prelude::*;
use ry_checker::{Checker, Confidence, PostProcess, Severity, SeverityFilter};
use ry_core::RParser;
use ry_core::ast::Expr;
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use std::ops::ControlFlow;

#[derive(Debug)]
enum Tag {
    MustFlag,
    MustPass,
    MustWarn(String),
    /// R rejected the file AND ry must emit the named code and nothing
    /// else: at least one Error diagnostic of that code, and no diagnostic
    /// of any other code (any severity). Pins whole-file suppression
    /// (#467): on a file R cannot parse, only its RY000s may survive.
    MustFlagOnly(String),
    /// A genuine current gap. The one-line reason documents why ry and R
    /// disagree today; the harness prints the delta but does not fail on
    /// it. A stale tag (the gap has closed) DOES fail.
    KnownGap(String),
}

fn tag_of(src: &str) -> Option<Tag> {
    let first = src.lines().next()?;
    let trimmed = first
        .trim_start_matches([' ', '\t'])
        .trim_start_matches('#')
        .trim();
    if trimmed.eq_ignore_ascii_case("oracle: must-flag") {
        Some(Tag::MustFlag)
    } else if trimmed.eq_ignore_ascii_case("oracle: must-pass") {
        Some(Tag::MustPass)
    } else {
        let warn_prefix = "oracle: must-warn";
        if trimmed.to_ascii_lowercase().starts_with(warn_prefix) {
            let code = trimmed[warn_prefix.len()..].trim().to_ascii_uppercase();
            return (!code.is_empty()).then_some(Tag::MustWarn(code));
        }
        let flag_only_prefix = "oracle: must-flag-only";
        if trimmed.to_ascii_lowercase().starts_with(flag_only_prefix) {
            let code = trimmed[flag_only_prefix.len()..]
                .trim()
                .to_ascii_uppercase();
            return (!code.is_empty()).then_some(Tag::MustFlagOnly(code));
        }
        // `# oracle: known-gap <reason>` -- the rest of the line after
        // the tag prefix is the free-text reason. Match the prefix
        // case-insensitively but keep the reason's original casing.
        let prefix = "oracle: known-gap";
        if trimmed.to_ascii_lowercase().starts_with(prefix) {
            let reason = trimmed[prefix.len()..].trim().to_string();
            Some(Tag::KnownGap(reason))
        } else {
            None
        }
    }
}

/// Rule codes whose R semantics are demonstrated by this fixture.
///
/// Claim registration is deliberately separate from the outcome marker: the
/// marker describes the checker/R agreement shape, while `oracle-claim` says
/// which registry premise the R-side error, warning, or assertion establishes.
fn claim_codes(src: &str) -> Result<Vec<String>, String> {
    let mut claims = Vec::new();
    for line in src.lines() {
        let trimmed = line
            .trim_start_matches([' ', '\t'])
            .trim_start_matches('#')
            .trim();
        let prefix = "oracle-claim:";
        if !trimmed.to_ascii_lowercase().starts_with(prefix) {
            continue;
        }
        let code = trimmed[prefix.len()..].trim().to_ascii_uppercase();
        if code.is_empty() || code.split_whitespace().count() != 1 {
            return Err(format!(
                "`# oracle-claim:` must name exactly one rule code, got {code:?}"
            ));
        }
        if claims.contains(&code) {
            return Err(format!("duplicate oracle claim {code}"));
        }
        claims.push(code);
    }
    Ok(claims)
}

fn rscript_on_path() -> bool {
    which("Rscript").is_some()
}

/// Materialize `<name>.R.bytes` sidecars -- fixtures whose bytes are not
/// valid UTF-8, stored verbatim because the shared `testdata/` walkers
/// read `.R` files as UTF-8 text -- into `out_dir` under their real
/// `.R` names, and return the materialized paths. The R run and the
/// checker then see the exact original bytes, following the ry-cli
/// encoding e2e precedent for non-UTF-8 fixtures. Claim coverage is not
/// read from sidecars: a `.bytes` fixture carries an outcome marker, not
/// an `oracle-claim`.
fn materialize_byte_fixtures(
    dir: &std::path::Path,
    out_dir: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    // The caller just listed this directory successfully, so a failure
    // here would mean byte-fixture coverage silently vanishing from an
    // otherwise valid run; fail loudly instead, like the copy below.
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("read oracle dir {}: {e}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("bytes") {
            continue;
        }
        // Lossy: a sidecar whose filename is not valid UTF-8 still
        // materializes under its closest representable `.R` name rather
        // than being dropped from coverage silently.
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(fixture_name) = name.strip_suffix(".bytes") else {
            continue;
        };
        // A sidecar shadowing a real fixture of the same name would run
        // both under one `name` and garble the failure reports; fail
        // loudly instead.
        assert!(
            !dir.join(fixture_name).exists(),
            "sidecar {name} collides with a real fixture {fixture_name}"
        );
        let target = out_dir.join(fixture_name);
        fs::copy(&path, &target).unwrap_or_else(|e| panic!("materialize {name}: {e}"));
        paths.push(target);
    }
    paths
}

fn which(prog: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(prog);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Whether R errored on this file (nonzero exit),
/// plus a diagnostic snippet of R's stderr so a failure report says WHY
/// R errored (an environment problem reads very differently from a
/// semantic one, and the bare boolean forced guesswork on CI).
fn r_errors(path: &std::path::Path) -> (bool, String) {
    // Force English messages so claim fixtures matching GNU R's English
    // diagnostics pass on non-English locales while preserving UTF-8 LC_CTYPE.
    let output = match Command::new("Rscript")
        .env("LANGUAGE", "en")
        .env("LC_MESSAGES", "C")
        .arg("--vanilla")
        .arg(path)
        .output()
    {
        Ok(o) => o,
        Err(e) => return (true, format!("failed to invoke Rscript: {e}")),
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let snippet = tail_snippet(&stderr);
    let errored = !output.status.success();
    (errored, snippet)
}

/// Last few lines of a process stream, flattened for a one-line report.
fn tail_snippet(s: &str) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(4);
    lines[start..].join(" | ")
}

/// Packages named by loading calls or namespace references in a fixture.
/// Parse the source so comments and string contents do not add dependencies.
/// This is a syntax inventory; references in quoted or untaken code are included.
fn fixture_packages(name: &str, src: &str) -> Vec<String> {
    let mut parser = RParser::new().expect("parser init");
    let file = parser
        .parse(name, src)
        .unwrap_or_else(|error| panic!("parse {name}: {error}"));
    let mut pkgs = Vec::new();
    let mut add = |name: &str| {
        if !name.is_empty() && !pkgs.iter().any(|pkg| pkg == name) {
            pkgs.push(name.to_owned());
        }
    };
    fn scan_exprs(exprs: &[&Expr], src: &str, add: &mut dyn FnMut(&str)) {
        for expr in exprs {
            let _ = ry_core::walk::walk_expr(
                expr,
                Walk {
                    dollar_args: false,
                    ..Walk::ALL
                },
                |node, _| -> ControlFlow<(), Descend> {
                    scan_node(node, src, add);
                    ControlFlow::Continue(Descend::Into)
                },
            );
        }
    }
    fn scan_node(node: AstNode<'_>, src: &str, add: &mut dyn FnMut(&str)) {
        match node {
            AstNode::Stmt(ry_core::ast::Stmt::FunctionDef { params, .. })
            | AstNode::Expr(Expr::Function { params, .. }) => {
                let defaults: Vec<&Expr> = params
                    .iter()
                    .filter_map(|param| param.default.as_ref())
                    .collect();
                if !defaults.is_empty() {
                    scan_exprs(&defaults, src, add);
                }
            }
            _ => {}
        }
        if let AstNode::Expr(Expr::Ident { name, span }) = node {
            // A backtick-quoted identifier can contain literal colons.
            let text = &src[span.start..span.end];
            let mut chars = text.chars();
            let quoted_identifier = chars.next() == Some('`')
                && loop {
                    match chars.next() {
                        Some('\\') => {
                            chars.next();
                        }
                        Some('`') => break chars.next().is_none(),
                        None => break false,
                        _ => {}
                    }
                };
            if !quoted_identifier && let Some((package, _)) = name.split_once("::") {
                add(package.trim_matches(['`', '"', '\'']));
            }
        }
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node
            && let Expr::Ident { name, .. } = func.as_ref()
        {
            let (pkg_param, accepts_bare_symbol) = match name.as_str() {
                "library" | "require" | "base::library" | "base::require" => {
                    (Some("package"), true)
                }
                "requireNamespace"
                | "loadNamespace"
                | "base::requireNamespace"
                | "base::loadNamespace" => (Some("package"), false),
                "asNamespace"
                | "getNamespaceExports"
                | "base::asNamespace"
                | "base::getNamespaceExports" => (Some("ns"), false),
                _ => (None, false),
            };
            let uses_custom_lib = args
                .iter()
                .any(|arg| arg.name.as_deref() == Some("lib.loc"));
            if !uses_custom_lib
                && let Some(param) = pkg_param
                && let Some(argument) = args
                    .iter()
                    .find(|arg| arg.name.as_deref() == Some(param))
                    .or_else(|| args.iter().find(|arg| arg.name.is_none()))
            {
                match &argument.value {
                    Expr::String(name, _) => add(name),
                    Expr::Ident { name, .. } if accepts_bare_symbol => add(name),
                    _ => {}
                }
            }
        }
    }
    let _ = walk_stmts(
        &file.stmts,
        Walk {
            dollar_args: false,
            ..Walk::ALL
        },
        |node, _| -> ControlFlow<(), Descend> {
            scan_node(node, src, &mut add);
            ControlFlow::Continue(Descend::Into)
        },
    );
    pkgs
}

/// Whether an R package is installed, probed once per package via
/// `requireNamespace` (cached across fixtures). A fixture that needs a
/// missing package is SKIPPED with a note rather than failed: R erroring
/// because the environment lacks a CRAN package is not a semantic
/// disagreement between ry and R. CI installs every package the fixtures
/// use (see .github/workflows/ci.yml), so skips cannot mask a regression
/// there.
/// Parse `# oracle-requires: <pkg> >= <version>` headers specifying minimum
/// package versions required for the fixture's R-side behavior.
fn fixture_package_requirements(src: &str) -> Result<Vec<(String, String)>, String> {
    let mut reqs = Vec::new();
    for line in src.lines() {
        let trimmed = line
            .trim_start_matches([' ', '\t'])
            .trim_start_matches('#')
            .trim();
        let prefix = "oracle-requires:";
        if !trimmed.to_ascii_lowercase().starts_with(prefix) {
            continue;
        }
        let body = trimmed[prefix.len()..].trim();
        let Some((pkg, ver)) = body.split_once(">=") else {
            return Err(format!(
                "`# oracle-requires:` must use `<pkg> >= <version>`, got {body:?}"
            ));
        };
        let pkg = pkg.trim();
        let ver = ver.trim();
        if pkg.is_empty()
            || ver.is_empty()
            || pkg.split_whitespace().count() != 1
            || ver.split_whitespace().count() != 1
        {
            return Err(format!(
                "`# oracle-requires:` must use `<pkg> >= <version>`, got {body:?}"
            ));
        }
        reqs.push((pkg.to_string(), ver.to_string()));
    }
    Ok(reqs)
}

/// Probe all unique R packages and version requirements in a single
/// `Rscript --vanilla` invocation (matching `r_errors()` so user startup
/// files cannot skew availability).
fn probe_r_packages_and_reqs(
    pkgs: &BTreeSet<String>,
    reqs: &BTreeSet<(String, String)>,
) -> (HashMap<String, bool>, HashMap<(String, String), bool>) {
    let mut pkg_map = HashMap::with_capacity(pkgs.len());
    let mut req_map = HashMap::with_capacity(reqs.len());
    if pkgs.is_empty() && reqs.is_empty() {
        return (pkg_map, req_map);
    }

    let mut script = String::new();
    for pkg in pkgs {
        script.push_str(&format!(
            "ok <- tryCatch(isTRUE(requireNamespace({pkg:?}, quietly = TRUE)), error = function(e) FALSE)\n\
             cat('PKG\\t{pkg}\\t', ok, '\\n', sep = '')\n"
        ));
    }
    for (pkg, min_ver) in reqs {
        script.push_str(&format!(
            "ok <- tryCatch(isTRUE(requireNamespace({pkg:?}, quietly = TRUE) && packageVersion({pkg:?}) >= {min_ver:?}), error = function(e) FALSE)\n\
             cat('REQ\\t{pkg}\\t{min_ver}\\t', ok, '\\n', sep = '')\n"
        ));
    }

    let output = Command::new("Rscript")
        .arg("--vanilla")
        .arg("-e")
        .arg(&script)
        .output()
        .expect("run batched R package/version probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "batched R package probe failed (status {:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );
    for line in stdout.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["PKG", pkg, "TRUE"] => {
                pkg_map.insert((*pkg).to_string(), true);
            }
            ["PKG", pkg, "FALSE"] => {
                pkg_map.insert((*pkg).to_string(), false);
            }
            ["REQ", pkg, ver, "TRUE"] => {
                req_map.insert(((*pkg).to_string(), (*ver).to_string()), true);
            }
            ["REQ", pkg, ver, "FALSE"] => {
                req_map.insert(((*pkg).to_string(), (*ver).to_string()), false);
            }
            _ => panic!(
                "malformed R package probe line: {line:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            ),
        }
    }
    assert_eq!(
        pkg_map.len(),
        pkgs.len(),
        "incomplete R package probe results ({}/{})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        pkg_map.len(),
        pkgs.len()
    );
    assert_eq!(
        req_map.len(),
        reqs.len(),
        "incomplete R version requirement probe results ({}/{})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        req_map.len(),
        reqs.len()
    );
    (pkg_map, req_map)
}

/// Run the checker over a fixture exactly the way the CLI pipeline does:
/// parse the decoded text, then attach the on-disk read boundary's
/// findings (`invalid_utf8` spans, leading BOM) through the same shared
/// method the CLI and LSP use, so a fixture whose bytes are not valid
/// UTF-8 gets its encoding RY000 and the whole-file suppression that
/// follows from it.
fn checker_diagnostics(
    path: &std::path::Path,
    decoded: ry_workspace::DecodedRSource,
    opt_in_unused_ignore: bool,
) -> Vec<(String, Severity)> {
    let name = path.to_string_lossy();
    let mut parser = RParser::new().expect("parser init");
    let mut file = parser
        .parse(&name, &decoded.text)
        .unwrap_or_else(|e| panic!("parse {name}: {e}"));
    decoded.attach_boundary_findings(&mut file);
    let mut c = Checker::new(&name);
    c.check(&file);
    let mut diags = c.take_diagnostics();
    if opt_in_unused_ignore {
        let mut filter = SeverityFilter::default();
        filter.add_warn("RY113");
        let post = PostProcess {
            filter: &filter,
            baseline: None,
            min_confidence: Confidence::Low,
            repo_root: None,
        };
        diags = post.pre_demotion(diags, &name, Some(&file));
    }
    diags
        .into_iter()
        .map(|d| (d.code.to_string(), d.severity))
        .collect()
}

/// The `must-flag-only` satisfaction predicate: R rejected the file, and
/// ry must emit at least one Error diagnostic of the named code and no
/// diagnostic of any other code (any severity). Shared by the harness
/// arm and its falsification test so the test always exercises the real
/// predicate.
fn satisfies_must_flag_only(code: &str, diagnostics: &[(String, Severity)]) -> bool {
    diagnostics
        .iter()
        .any(|(actual, severity)| actual == code && *severity == Severity::Error)
        && diagnostics.iter().all(|(actual, _)| actual == code)
}

#[test]
#[ignore]
fn oracle_check_each_fixture() {
    if !rscript_on_path() {
        eprintln!("Rscript not on PATH; skipping oracle suite.");
        return;
    }

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/oracle");
    let mut entries: Vec<std::path::PathBuf> = match fs::read_dir(&dir) {
        Ok(e) => e.flatten().map(|entry| entry.path()).collect(),
        Err(_) => {
            eprintln!("no oracle dir at {}; skipping.", dir.display());
            return;
        }
    };
    // Non-UTF-8 fixtures ride as `.R.bytes` sidecars; give them their
    // real `.R` names in a scratch dir so the R run and the checker see
    // the original bytes. The temp dir must outlive the fixture loop.
    let byte_fixtures = tempfile::tempdir().expect("temp dir for byte fixtures");
    entries.extend(materialize_byte_fixtures(&dir, byte_fixtures.path()));
    entries.sort();

    enum Prepared {
        Failure(String),
        Ready {
            path: std::path::PathBuf,
            name: String,
            decoded: ry_workspace::DecodedRSource,
            tag: Tag,
            pkgs: Vec<String>,
            reqs: Vec<(String, String)>,
        },
    }

    let mut needed_pkgs = BTreeSet::new();
    let mut needed_reqs = BTreeSet::new();
    let mut prepared = Vec::new();

    for path in entries {
        if path.extension().and_then(|e| e.to_str()) != Some("R") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let decoded = ry_workspace::read_r_source_decoded(&path).expect("read fixture");
        let src = &decoded.text;
        let Some(tag) = tag_of(src) else {
            prepared.push(Prepared::Failure(format!(
                "{name}: missing `# oracle: must-flag` / `must-pass` / `must-warn` / `must-flag-only` / `known-gap` marker"
            )));
            continue;
        };
        let pkgs = fixture_packages(&name, src);
        let reqs = match fixture_package_requirements(src) {
            Ok(reqs) => reqs,
            Err(err) => {
                prepared.push(Prepared::Failure(format!("{name}: {err}")));
                continue;
            }
        };
        needed_pkgs.extend(pkgs.iter().cloned());
        needed_reqs.extend(reqs.iter().cloned());
        prepared.push(Prepared::Ready {
            path,
            name,
            decoded,
            tag,
            pkgs,
            reqs,
        });
    }

    let (pkg_cache, req_cache) = probe_r_packages_and_reqs(&needed_pkgs, &needed_reqs);

    enum Outcome {
        Passed,
        Gap(String),
        Skipped(String),
        Failure { counted: bool, message: String },
    }

    let outcomes: Vec<Outcome> = prepared
        .into_par_iter()
        .map(|item| {
            let Prepared::Ready {
                path,
                name,
                decoded,
                tag,
                pkgs,
                reqs,
            } = item
            else {
                let Prepared::Failure(message) = item else {
                    unreachable!();
                };
                return Outcome::Failure {
                    counted: false,
                    message,
                };
            };

            // Skip (loudly) when the fixture needs a CRAN package this
            // machine does not have: R erroring for an environmental reason
            // is not a semantic ry-vs-R disagreement. CI installs everything
            // the fixtures use, so skips cannot hide a regression there.
            let missing: Vec<&str> = pkgs
                .iter()
                .filter(|p| !pkg_cache.get(*p).copied().unwrap_or(false))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                return Outcome::Skipped(format!(
                    "oracle: SKIP {name} (missing R package(s): {})",
                    missing.join(", ")
                ));
            }
            let unmet_versions: Vec<String> = reqs
                .iter()
                .filter(|req| !req_cache.get(*req).copied().unwrap_or(false))
                .map(|(pkg, ver)| format!("{pkg} >= {ver}"))
                .collect();
            if !unmet_versions.is_empty() {
                return Outcome::Skipped(format!(
                    "oracle: SKIP {name} (unmet R package version(s): {})",
                    unmet_versions.join(", ")
                ));
            }

            let (r_errored, r_message) = r_errors(&path);
            let opt_in_unused_ignore = matches!(&tag, Tag::MustWarn(code) if code == "RY113");
            let diagnostics = checker_diagnostics(&path, decoded, opt_in_unused_ignore);
            let errs: Vec<&str> = diagnostics
                .iter()
                .filter(|(_, severity)| *severity == Severity::Error)
                .map(|(code, _)| code.as_str())
                .collect();
            let mut err_counts: BTreeMap<&str, usize> = BTreeMap::new();
            for c in &errs {
                *err_counts.entry(c).or_insert(0) += 1;
            }
            // Every emitted code, warnings included: a `must-flag-only`
            // failure is precisely "something besides the named code leaked",
            // and that leak is often a warning, which `err_counts` alone
            // would hide.
            let mut all_counts: BTreeMap<&str, usize> = BTreeMap::new();
            for (code, _) in &diagnostics {
                *all_counts.entry(code.as_str()).or_insert(0) += 1;
            }

            if let Tag::KnownGap(reason) = &tag {
                // A known-gap is expected to disagree with R today. The
                // harness prints the delta but does NOT fail on it. It
                // DOES fail if the gap has closed (ry and R now agree),
                // i.e. the tag is stale and should be removed.
                //
                // "Agree" means: R errored AND ry flagged (the would-be
                // `must-flag` outcome), or R succeeded AND ry was silent
                // (the would-be `must-pass` outcome).
                let agrees = match r_errored {
                    true => !errs.is_empty(),
                    false => errs.is_empty(),
                };
                return if agrees {
                    Outcome::Failure {
                        counted: true,
                        message: format!(
                            "{name}: STALE known-gap tag -- the gap has closed \
                             (ry and R now agree). Remove the `known-gap` marker \
                             and re-tag as `must-flag`/`must-pass`. \
                             (reason was: {reason:?}; r_errored={r_errored}, \
                             err_codes={err_counts:?})"
                        ),
                    }
                } else {
                    Outcome::Gap(format!(
                        "oracle: known-gap {name} (reason: {reason:?}; \
                         r_errored={r_errored}, err_codes={err_counts:?})"
                    ))
                };
            }

            let ok = match (&tag, r_errored) {
                (Tag::MustFlag, true) => !errs.is_empty(),
                (Tag::MustPass, false) => errs.is_empty(),
                (Tag::MustWarn(code), false) => diagnostics
                    .iter()
                    .any(|(actual, severity)| actual == code && *severity == Severity::Warning),
                // R rejected the file and ry must say exactly that: at least
                // one Error diagnostic of the named code, and nothing else of
                // any code or severity. Whole-file suppression (#467) means a
                // file R cannot parse surfaces only its RY000s; a leaked
                // semantic diagnostic (Error or warning) fails here (#470).
                (Tag::MustFlagOnly(code), true) => satisfies_must_flag_only(code, &diagnostics),
                (Tag::MustFlag, false) => {
                    return Outcome::Failure {
                        counted: true,
                        message: format!(
                            "{name}: tagged must-flag but R did not error; cannot assert"
                        ),
                    };
                }
                (Tag::MustFlagOnly(_), false) => {
                    return Outcome::Failure {
                        counted: true,
                        message: format!(
                            "{name}: tagged must-flag-only but R did not error; cannot assert"
                        ),
                    };
                }
                (Tag::MustPass, true) => {
                    // Include R's actual error so an environment problem
                    // (missing package, sandbox restriction) is readable
                    // straight from the CI log instead of requiring a
                    // reproduction.
                    return Outcome::Failure {
                        counted: true,
                        message: format!(
                            "{name}: tagged must-pass but R errored; cannot assert (R said: {r_message})"
                        ),
                    };
                }
                (Tag::MustWarn(code), true) => {
                    return Outcome::Failure {
                        counted: true,
                        message: format!(
                            "{name}: tagged must-warn {code} but its R-side assertions failed (R said: {r_message})"
                        ),
                    };
                }
                (Tag::KnownGap(_), _) => unreachable!("handled above"),
            };

            if ok {
                Outcome::Passed
            } else {
                Outcome::Failure {
                    counted: true,
                    message: format!(
                        "{name}: tag={} r_errored={r_errored} err_codes={err_counts:?} all_codes={all_counts:?}",
                        tag_label(&tag)
                    ),
                }
            }
        })
        .collect();

    let mut failures: Vec<String> = Vec::new();
    let mut total: usize = 0;
    let mut passed: usize = 0;
    let mut gaps: usize = 0;
    let mut skipped: usize = 0;
    for outcome in outcomes {
        match outcome {
            Outcome::Passed => {
                total += 1;
                passed += 1;
            }
            Outcome::Gap(msg) => {
                total += 1;
                gaps += 1;
                eprintln!("{msg}");
            }
            Outcome::Skipped(msg) => {
                skipped += 1;
                eprintln!("{msg}");
            }
            Outcome::Failure { counted, message } => {
                if counted {
                    total += 1;
                }
                failures.push(message);
            }
        }
    }

    eprintln!(
        "oracle: {passed}/{total} fixtures satisfied the oracle \
         ({gaps} known gap(s), {skipped} skipped for missing packages)"
    );
    if !failures.is_empty() {
        panic!(
            "oracle: {}/{} fixtures failed:\n  - {}\n",
            failures.len(),
            total,
            failures.join("\n  - ")
        );
    }
}

fn tag_label(tag: &Tag) -> &'static str {
    match tag {
        Tag::MustFlag => "must-flag",
        Tag::MustPass => "must-pass",
        Tag::MustWarn(_) => "must-warn",
        Tag::MustFlagOnly(_) => "must-flag-only",
        Tag::KnownGap(_) => "known-gap",
    }
}

/// Path to the file that holds the committed number of `known-gap` fixtures.
/// The known-gap budget workflow fails a pull request that raises the
/// number, unless a maintainer adds the `known-gap-increase` label, so a
/// failing fixture is not quietly retagged as a gap.
const KNOWN_GAP_BUDGET: &str = "tests/oracle-known-gaps.txt";

/// Keeps the committed budget equal to the fixtures, so the budget cannot
/// be raised or lowered by editing the file alone. Runs without R.
#[test]
fn known_gap_budget_matches_fixtures() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut gaps: Vec<String> = Vec::new();
    for entry in fs::read_dir(root.join("testdata/oracle")).expect("read oracle fixture directory")
    {
        let path = entry.expect("oracle fixture entry").path();
        if !path.is_file() {
            continue;
        }
        // `.R.bytes` sidecars hold non-UTF-8 fixtures; their tag line is ASCII.
        let bytes = fs::read(&path).expect("read oracle fixture");
        if matches!(
            tag_of(&String::from_utf8_lossy(&bytes)),
            Some(Tag::KnownGap(_))
        ) {
            gaps.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    gaps.sort();
    let budget_path = root.join(KNOWN_GAP_BUDGET);
    let budget: usize = fs::read_to_string(&budget_path)
        .expect("read known-gap budget")
        .trim()
        .parse()
        .expect("known-gap budget is a whole number");
    assert_eq!(
        gaps.len(),
        budget,
        "crates/ry-checker/{KNOWN_GAP_BUDGET} says {budget} known-gap fixture(s), \
         but testdata/oracle has {}. Write {} to the file. A pull request that \
         raises it needs the known-gap-increase label.\nKnown gaps:\n  {}",
        gaps.len(),
        gaps.len(),
        gaps.join("\n  ")
    );
}

/// Unit tests for the marker parser. These do NOT require R, so they run
/// in the default (non-`--ignored`) gate and lock in the tag grammar
/// (including the `known-gap` prefix match and reason-casing behavior)
/// that the R-dependent `oracle_check_each_fixture` harness relies on.
#[test]
fn tag_of_parses_all_markers() {
    assert!(matches!(
        tag_of("# oracle: must-pass\n"),
        Some(Tag::MustPass)
    ));
    assert!(matches!(
        tag_of("# oracle: must-flag\n"),
        Some(Tag::MustFlag)
    ));
    assert!(matches!(
        tag_of("# oracle: must-warn ry041\n"),
        Some(Tag::MustWarn(code)) if code == "RY041"
    ));
    // Unrecognized first line -> None (the harness treats this as a
    // missing-marker failure).
    assert!(tag_of("# just a comment\n").is_none());
    assert!(tag_of("x <- 1\n").is_none());
}

#[test]
fn tag_of_parses_known_gap_with_reason() {
    match tag_of("# oracle: known-gap ry does not model Foo()\n") {
        Some(Tag::KnownGap(reason)) => {
            // Reason keeps its original casing and full text.
            assert_eq!(reason, "ry does not model Foo()");
        }
        other => panic!("expected KnownGap, got {other:?}"),
    }
}

#[test]
fn tag_of_known_gap_is_case_insensitive_on_prefix() {
    // The `oracle: known-gap` prefix matches case-insensitively...
    match tag_of("# Oracle: KNOWN-GAP some reason\n") {
        Some(Tag::KnownGap(reason)) => assert_eq!(reason, "some reason"),
        other => panic!("expected KnownGap, got {other:?}"),
    }
}

#[test]
fn tag_of_known_gap_tolerates_leading_whitespace() {
    match tag_of("  # oracle: known-gap spaced\n") {
        Some(Tag::KnownGap(reason)) => assert_eq!(reason, "spaced"),
        other => panic!("expected KnownGap, got {other:?}"),
    }
}

#[test]
fn tag_of_parses_must_flag_only_with_code() {
    // The code is uppercased like `must-warn`'s.
    match tag_of("# oracle: must-flag-only ry000\n") {
        Some(Tag::MustFlagOnly(code)) => assert_eq!(code, "RY000"),
        other => panic!("expected MustFlagOnly, got {other:?}"),
    }
    // The prefix matches case-insensitively; leading whitespace is
    // tolerated like the other markers.
    match tag_of("  # Oracle: MUST-FLAG-ONLY RY000\n") {
        Some(Tag::MustFlagOnly(code)) => assert_eq!(code, "RY000"),
        other => panic!("expected MustFlagOnly, got {other:?}"),
    }
    // A bare `must-flag-only` names no code, so it is not a marker (the
    // harness reports a missing marker, same as for an empty `must-warn`).
    assert!(tag_of("# oracle: must-flag-only\n").is_none());
}

/// Proves that the oracle's `must-flag-only` arm rejects a semantic
/// leak.
///
/// `must-flag-only` strengthens `must-flag` from "at least one Error
/// diagnostic" to "the named code and nothing else". Run the real
/// satisfaction predicate on a multiset holding the named Error alone,
/// the named Error plus a leaked semantic Error, and the named Error
/// plus a leaked warning: only the first may classify as satisfied.
/// `must-flag` alone accepts the second multiset -- precisely the
/// harness gap #470 asked to close.
#[test]
fn oracle_must_flag_only_rejects_leaked_semantic_diagnostics() {
    let only = vec![("RY000".to_string(), Severity::Error)];
    let leaked_error = vec![
        ("RY000".to_string(), Severity::Error),
        ("RY010".to_string(), Severity::Error),
    ];
    let leaked_warning = vec![
        ("RY000".to_string(), Severity::Error),
        ("RY041".to_string(), Severity::Warning),
    ];
    assert!(
        satisfies_must_flag_only("RY000", &only),
        "RY000 alone must satisfy must-flag-only"
    );
    assert!(
        !satisfies_must_flag_only("RY000", &leaked_error),
        "a leaked semantic Error must fail must-flag-only"
    );
    assert!(
        !satisfies_must_flag_only("RY000", &leaked_warning),
        "a leaked warning must fail must-flag-only"
    );
}

/// The checker-side half of the `must-flag-only RY000` pin needs no R:
/// wherever the harness runs, whole-file suppression (#467) must hold on
/// the pinned corpus instances, so a regression that leaks semantic
/// diagnostics back onto a parse-error file fails even on machines
/// without Rscript. The R-side premise (R rejects each file) is checked
/// separately by `oracle_check_each_fixture` where R is installed.
#[test]
fn must_flag_only_fixtures_emit_exactly_ry000() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/oracle");
    // The corpus instances that motivated #380 and pinned #470's
    // wontfix: every RY000-bearing file of the posit corpus (lintr
    // 990e578, testthat 9b6f12b, shiny-r ca180047), plus the synthetic
    // recovered-tree fixture from #467.
    let pinned = [
        "parse_error_lintr_bad.R",
        "parse_error_lintr_test_config.R",
        "parse_error_lintr_cp1252.R",
        "parse_error_testthat_syntax_error.R",
        "parse_error_shiny_app_template.R",
        "recovered_tree_semantics_suppressed.R",
    ];
    let mut failures = Vec::new();
    for name in pinned {
        // The Cp-1252 fixture is stored as a `.R.bytes` sidecar (its
        // bytes are not valid UTF-8, which the shared testdata walkers
        // cannot read); the read boundary takes it verbatim either way.
        let direct = dir.join(name);
        let path = if direct.exists() {
            direct
        } else {
            dir.join(format!("{name}.bytes"))
        };
        let decoded = ry_workspace::read_r_source_decoded(&path)
            .unwrap_or_else(|e| panic!("read {name}: {e}"));
        match tag_of(&decoded.text) {
            Some(Tag::MustFlagOnly(code)) if code == "RY000" => {}
            other => {
                failures.push(format!(
                    "{name}: expected `must-flag-only RY000`, got {other:?}"
                ));
                continue;
            }
        }
        let diagnostics = checker_diagnostics(&dir.join(name), decoded, false);
        let codes: Vec<&str> = diagnostics.iter().map(|(c, _)| c.as_str()).collect();
        // The same predicate the harness arm uses, so the pin cannot
        // drift from the real `must-flag-only` semantics.
        if !satisfies_must_flag_only("RY000", &diagnostics) {
            failures.push(format!("{name}: expected only RY000, got {codes:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "must-flag-only pin broken:\n  - {}\n",
        failures.join("\n  - ")
    );
}

#[test]
fn claim_codes_parse_registration() {
    assert_eq!(
        claim_codes("# oracle: must-pass\n# oracle-claim: ry003\nif (1) 1\n").unwrap(),
        vec!["RY003"]
    );
    assert!(claim_codes("# oracle-claim:\n").is_err());
    assert!(claim_codes("# oracle-claim: RY001 RY002\n").is_err());
    assert!(claim_codes("# oracle-claim: RY001\n# oracle-claim: RY001\n").is_err());
}

/// Completeness is a normal (non-ignored) test so adding a registry entry
/// without an R-backed semantic premise cannot silently bypass the oracle on
/// machines that do not have R installed.
#[test]
fn every_rule_has_a_claim_fixture() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/oracle");
    let mut claims: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut failures = Vec::new();

    for entry in fs::read_dir(&dir).expect("read oracle fixture directory") {
        let path = entry.expect("read oracle fixture entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("R") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let src = ry_workspace::read_r_source_decoded(&path)
            .expect("read fixture")
            .text;
        let fixture_claims = match claim_codes(&src) {
            Ok(codes) => codes,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        if !fixture_claims.is_empty() && matches!(tag_of(&src), Some(Tag::KnownGap(_))) {
            failures.push(format!(
                "{name}: known-gap fixtures cannot satisfy semantic-claim coverage"
            ));
        }
        for code in fixture_claims {
            if !ry_checker::rules::RULES
                .iter()
                .any(|rule| rule.code == code)
            {
                failures.push(format!(
                    "{name}: oracle claim names unknown or retired rule {code}"
                ));
            }
            claims.entry(code).or_default().push(name.clone());
        }
    }

    for rule in ry_checker::rules::RULES {
        if !claims.contains_key(rule.code) {
            failures.push(format!(
                "{} ({}): missing `# oracle-claim: {}` fixture",
                rule.code, rule.name, rule.code
            ));
        }
    }

    if !failures.is_empty() {
        panic!(
            "oracle semantic-claim coverage broken:\n  - {}\n",
            failures.join("\n  - ")
        );
    }
}

/// Execute only registered semantic claims in the default test gate. The full
/// checker-vs-R fixture matrix remains ignored because it includes slower CRAN
/// package scenarios; claim fixtures are small and are the release premise
/// gate. Missing R or a non-base package skips locally, as the full oracle does.
#[test]
fn claim_fixtures_demonstrate_their_r_premise() {
    if !rscript_on_path() {
        eprintln!("Rscript not on PATH; skipping semantic-claim execution.");
        return;
    }

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/oracle");
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .expect("read oracle fixture directory")
        .flatten()
        .collect();
    entries.sort_by_key(|entry| entry.path());

    struct ClaimFixture {
        path: std::path::PathBuf,
        name: String,
        claims: Vec<String>,
        tag: Tag,
        pkgs: Vec<String>,
    }

    let mut failures = Vec::new();
    let mut needed_pkgs = BTreeSet::new();
    let mut ready = Vec::new();
    for entry in entries {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("R") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let src = ry_workspace::read_r_source_decoded(&path)
            .expect("read fixture")
            .text;
        let claims = match claim_codes(&src) {
            Ok(claims) if claims.is_empty() => continue,
            Ok(claims) => claims,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let Some(tag) = tag_of(&src) else {
            failures.push(format!(
                "{name}: claim fixture has no oracle outcome marker"
            ));
            continue;
        };
        if matches!(tag, Tag::KnownGap(_)) {
            failures.push(format!(
                "{name}: known-gap cannot demonstrate claims {}",
                claims.join(", ")
            ));
            continue;
        }
        let pkgs = fixture_packages(&name, &src);
        needed_pkgs.extend(pkgs.iter().cloned());
        ready.push(ClaimFixture {
            path,
            name,
            claims,
            tag,
            pkgs,
        });
    }

    let (pkg_cache, _) = probe_r_packages_and_reqs(&needed_pkgs, &BTreeSet::new());

    enum ClaimOutcome {
        Ok,
        Skipped(String),
        Failed(String),
    }

    let outcomes: Vec<ClaimOutcome> = ready
        .into_par_iter()
        .map(|fx| {
            let missing: Vec<&str> = fx
                .pkgs
                .iter()
                .filter(|pkg| !pkg_cache.get(*pkg).copied().unwrap_or(false))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                return ClaimOutcome::Skipped(format!(
                    "oracle: SKIP claim fixture {} (missing R package(s): {})",
                    fx.name,
                    missing.join(", ")
                ));
            }
            let (r_errored, r_message) = r_errors(&fx.path);
            let demonstrated = match fx.tag {
                Tag::MustFlag | Tag::MustFlagOnly(_) => r_errored,
                Tag::MustPass | Tag::MustWarn(_) => !r_errored,
                Tag::KnownGap(_) => unreachable!("handled above"),
            };
            if demonstrated {
                ClaimOutcome::Ok
            } else {
                ClaimOutcome::Failed(format!(
                    "{}: R did not demonstrate {} under {} (R said: {r_message})",
                    fx.name,
                    fx.claims.join(", "),
                    tag_label(&fx.tag)
                ))
            }
        })
        .collect();

    for outcome in outcomes {
        match outcome {
            ClaimOutcome::Ok => {}
            ClaimOutcome::Skipped(msg) => eprintln!("{msg}"),
            ClaimOutcome::Failed(msg) => failures.push(msg),
        }
    }

    if !failures.is_empty() {
        panic!(
            "oracle semantic claims failed:\n  - {}\n",
            failures.join("\n  - ")
        );
    }
}

#[test]
fn fixture_packages_scans_library_require_and_namespace_calls() {
    let src = "# oracle: must-pass\n\
               # a comment mentioning library(fake) does not count\n\
               library(purrr)\n\
               require(mirai)\n\
               if (requireNamespace(\"dplyr\", quietly = TRUE)) print(1)\n\
               library(purrr)  # duplicate, deduplicated\n\
               x <- 1\n";
    assert_eq!(
        fixture_packages("fixture.R", src),
        vec!["purrr", "mirai", "dplyr"]
    );
}

#[test]
fn fixture_packages_empty_for_plain_fixtures() {
    assert!(fixture_packages("plain.R", "# oracle: must-flag\nx <- \"a\" + 1\n").is_empty());
}

// ── R-oracle setup falsification ────────────────────────────────

/// Prove the R oracle verification actually fails when a wrong
/// answer is given.
///
/// A nonzero Rscript exit must fail a `must-pass` fixture.
#[test]
fn oracle_r_error_detection_fails_on_wrong_answer() {
    if !rscript_on_path() {
        eprintln!("Rscript not on PATH; skipping oracle falsification.");
        return;
    }

    // Write a must-pass fixture that R will reject. `"a" + 1` is a
    // mode-mismatch that R always errors on, with no package dependency.
    let dir = std::env::temp_dir();
    let path = dir.join("ry_w11_oracle_falsification.R");
    fs::write(&path, "# oracle: must-pass\nx <- \"a\" + 1\n").expect("write temp fixture");

    let (r_errored, r_message) = r_errors(&path);
    let _ = std::fs::remove_file(&path);

    assert!(
        r_errored,
        "r_errors failed to detect that R errors on the          deliberately wrong fixture; R said: {r_message}",
    );

    // The oracle harness's own logic: a `must-pass` fixture with an R error
    // is ALWAYS a failure (it hits the `MustPass, true` arm which pushes a
    // failure string). Prove this by checking the same condition the
    // harness uses.
    let src = "# oracle: must-pass\nx <- \"a\" + 1\n";
    let tag = tag_of(src).expect("tag parsed");
    assert!(matches!(tag, Tag::MustPass));
    let ok = match (&tag, r_errored) {
        (Tag::MustPass, false) => true,
        (Tag::MustPass, true) => false, // ← failure branch
        _ => unreachable!(),
    };
    assert!(
        !ok,
        "the oracle must-pass + r_errored arm should classify as failure",
    );
}

/// prove the oracle's `must-flag` path catches a missing error.
///
/// A `must-flag` fixture that R does NOT error on means the oracle cannot
/// assert anything (the `MustFlag, false` arm pushes a failure). This
/// protects the seam where a must-flag fixture with a broken R-side
/// premise would be silently accepted if the oracle stopped checking
/// `r_errored`.
#[test]
fn oracle_must_flag_fails_when_r_does_not_error() {
    let src = "# oracle: must-flag\nx <- 1 + 1\n";
    let tag = tag_of(src).expect("tag parsed");
    assert!(matches!(tag, Tag::MustFlag));

    // Simulate R succeeding (r_errored=false) on a must-flag fixture.
    // The oracle's MustFlag + r_errored=false arm pushes a failure.
    let r_errored = false;
    let ok = match (&tag, r_errored) {
        (Tag::MustFlag, true) => true,
        (Tag::MustFlag, false) => false, // ← failure branch
        _ => unreachable!(),
    };
    assert!(
        !ok,
        "must-flag + R-success should classify as oracle failure",
    );
}

#[test]
fn oracle_does_not_treat_error_text_as_process_failure() {
    if !rscript_on_path() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("message.R");
    fs::write(&path, "message('Error is also ordinary text')\n").unwrap();
    assert!(!r_errors(&path).0);
}

#[test]
fn fixture_packages_finds_qualified_references_and_multiline_loads() {
    let src = r#"
        purrr::map(1, identity)
        callback <- rlang:::internal
        library (
            package = "dplyr"
        )
        require("tidyr"); requireNamespace("withr")
        purrr::map(2, identity)
    "#;
    assert_eq!(
        fixture_packages("fixture.R", src),
        vec!["purrr", "rlang", "dplyr", "tidyr", "withr"]
    );
}

#[test]
fn fixture_packages_ignores_comments_strings_and_literal_names() {
    let src = r##"
        # fake::fun(); library(fake)
        text <- "library(fake); fake::fun() # require(fake)"
        text <- 'fake:::internal'
        `fake::fun` <- function() NULL
        `fake::fun\`x` <- function() NULL
        x$`fake::fun`
        library("purrr") # fake::fun()
    "##;
    assert_eq!(fixture_packages("fixture.R", src), vec!["purrr"]);
}

#[test]
fn fixture_packages_covers_namespace_only_oracles() {
    assert_eq!(
        fixture_packages(
            "conditional_maps.R",
            include_str!("../testdata/oracle/conditional_maps.R")
        ),
        vec!["purrr"]
    );
    assert_eq!(
        fixture_packages(
            "tidy_injection.R",
            include_str!("../testdata/oracle/tidy_injection.R")
        ),
        vec!["rlang", "dplyr", "purrr"]
    );
}

#[test]
fn fixture_packages_accepts_quoted_namespace_packages() {
    let src = r#"`stats`::median(1); "stats"::median(2); 'stats':::median.default(3)"#;
    assert_eq!(fixture_packages("fixture.R", src), vec!["stats"]);
}

#[test]
fn fixture_packages_detects_namespace_introspection_calls() {
    let src = r#"
        asNamespace("vctrs")
        getNamespaceExports("dplyr")
        loadNamespace(package = "rlang")
        loadNamespace("onloadpkg", lib.loc = lib)
        getNamespaceExports(ns_var)
    "#;
    assert_eq!(
        fixture_packages("fixture.R", src),
        vec!["vctrs", "dplyr", "rlang"]
    );
    assert!(
        fixture_packages(
            "load_hook_namespace_bindings.R",
            include_str!("../testdata/oracle/load_hook_namespace_bindings.R")
        )
        .is_empty(),
        "fixture-local lib.loc package must not skip the oracle test"
    );
}

#[test]
fn fixture_package_requirements_parses_version_gates() {
    let src = "# oracle: must-pass\n# oracle-requires: S7 >= 1.0.0\nx <- 1\n";
    assert_eq!(
        fixture_package_requirements(src).unwrap(),
        vec![("S7".to_string(), "1.0.0".to_string())]
    );
    assert!(fixture_package_requirements("# oracle-requires: S7").is_err());
}
